//! Accepting connections, dispatching streams and connecting to peers.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use noosync_identity::DeviceId;
use noosync_ipc::Event;
use noosync_network::{PeerConnection, RecvStream, SendStream};
use noosync_permissions::Capability;
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};

use crate::{AgentError, Inner};

/// Time allowed for the first message on a new stream.
const FIRST_MESSAGE_TIMEOUT: Duration = Duration::from_secs(15);
/// Unpaired peers may hold at most this many connections at once.
const MAX_UNTRUSTED_CONNECTIONS: usize = 8;
/// Candidate addresses dialled concurrently when connecting to a device.
const MAX_PARALLEL_CONNECTS: usize = 12;

pub async fn accept_loop(inner: Arc<Inner>) {
    while let Some(incoming) = inner.endpoint.accept().await {
        let inner = inner.clone();
        tokio::spawn(async move {
            match inner.endpoint.complete(incoming).await {
                Ok(conn) => {
                    tokio::spawn(learn_addresses(inner.clone(), conn.clone()));
                    serve_connection(inner, conn).await;
                }
                Err(e) => tracing::debug!("incoming handshake failed: {e}"),
            }
        });
    }
    tracing::debug!("accept loop finished");
}

fn untrusted_connection_count(inner: &Inner) -> usize {
    let conns = inner.connections.lock().unwrap_or_else(|e| e.into_inner());
    conns
        .keys()
        .filter(|id| !inner.trust.is_trusted(**id).unwrap_or(false))
        .count()
}

/// Track a connection and serve streams the peer opens on it.
pub async fn serve_connection(inner: Arc<Inner>, conn: PeerConnection) {
    let peer = conn.peer_id();
    let trusted = inner.trust.is_trusted(peer).unwrap_or(false);
    if !trusted && untrusted_connection_count(&inner) >= MAX_UNTRUSTED_CONNECTIONS {
        tracing::warn!(peer = %peer.short(), "too many unpaired connections; refusing");
        conn.close(b"busy");
        return;
    }
    if trusted {
        let _ = inner
            .trust
            .touch(peer, Some(&conn.remote_addr().to_string()));
    }
    register(&inner, &conn);
    tracing::debug!(peer = %peer.short(), addr = %conn.remote_addr(), trusted, "connection established");
    loop {
        match conn.accept_bi().await {
            Ok((send, recv)) => {
                let inner = inner.clone();
                let conn = conn.clone();
                tokio::spawn(async move {
                    if let Err(e) = dispatch_stream(inner, conn, send, recv).await {
                        tracing::debug!("stream ended with error: {e}");
                    }
                });
            }
            Err(e) => {
                tracing::debug!(peer = %peer.short(), "connection closed: {e}");
                break;
            }
        }
    }
    unregister(&inner, &conn);
}

fn register(inner: &Inner, conn: &PeerConnection) {
    inner
        .connections
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(conn.peer_id(), conn.clone());
    inner.emit(Event::DevicesChanged);
}

fn unregister(inner: &Inner, conn: &PeerConnection) {
    let mut conns = inner.connections.lock().unwrap_or_else(|e| e.into_inner());
    if conns
        .get(&conn.peer_id())
        .is_some_and(|c| c.raw().stable_id() == conn.raw().stable_id())
    {
        conns.remove(&conn.peer_id());
    }
    drop(conns);
    inner.emit(Event::DevicesChanged);
}

async fn dispatch_stream(
    inner: Arc<Inner>,
    conn: PeerConnection,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Result<(), AgentError> {
    let env = tokio::time::timeout(FIRST_MESSAGE_TIMEOUT, read_envelope(&mut recv))
        .await
        .map_err(|_| AgentError::Timeout("first message"))??;
    let peer = conn.peer_id();
    let body = env
        .body
        .ok_or_else(|| AgentError::Invalid("empty message".into()))?;
    // Pairing is the only request an unpaired device may make.
    if let Body::PairRequest(req) = body {
        return crate::pairing::respond(inner, conn, send, recv, req).await;
    }
    // Each request needs its own permission: input control is never implied
    // by file transfer.
    let needed = match &body {
        Body::InputOpen(_) => Capability::Input,
        Body::RemoteOpen(_) => Capability::Screen,
        Body::AudioOpen(_) => Capability::Audio,
        _ => Capability::Transfer,
    };
    if let Err(denied) = inner.trust.authorize(peer, needed)? {
        inner
            .trust
            .audit(Some(peer), "denied", &format!("stream request: {denied}"))?;
        write_envelope(
            &mut send,
            &pb::Envelope::error(pb::ErrorCode::Unauthorized, denied.to_string()),
        )
        .await?;
        let _ = send.finish();
        return Ok(());
    }
    match body {
        Body::TransferOffer(offer) => {
            crate::transfers::handle_offer(inner, conn, send, recv, offer).await
        }
        Body::FileHeader(header) => {
            crate::transfers::handle_file(inner, conn, send, recv, header).await
        }
        Body::InputOpen(open) => crate::kvm::serve_input(inner, peer, send, recv, open).await,
        Body::RemoteOpen(open) => crate::remote::serve_remote(inner, peer, send, recv, open).await,
        Body::LinkShare(l) => crate::links::receive(inner, peer, send, l).await,
        Body::AudioOpen(_) => crate::audio::serve_audio(inner, peer, send, recv).await,
        Body::Ping(p) => {
            write_envelope(
                &mut send,
                &pb::Envelope::new(Body::Pong(pb::Pong {
                    nonce: p.nonce,
                    device: Some(inner.local_info()),
                })),
            )
            .await?;
            let _ = send.finish();
            Ok(())
        }
        _ => {
            write_envelope(
                &mut send,
                &pb::Envelope::error(pb::ErrorCode::BadRequest, "unexpected message"),
            )
            .await?;
            let _ = send.finish();
            Ok(())
        }
    }
}

/// Candidate addresses for a device: the address that worked last, what
/// discovery sees on this LAN, then every address the device reported
/// (LAN and Tailscale), so it is found from another network too. Tailscale
/// addresses go before other reported ones.
fn candidates(inner: &Inner, peer: DeviceId) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = Vec::new();
    let mut add = |a: SocketAddr| {
        if !out.contains(&a) {
            out.push(a);
        }
    };
    if let Ok(Some(dev)) = inner.trust.get(peer)
        && let Some(addr) = dev.last_addr.and_then(|a| a.parse().ok())
    {
        add(addr);
    }
    if let Some(ann) = inner
        .discovered
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&peer)
    {
        for ip in &ann.addresses {
            add(SocketAddr::new(*ip, ann.port));
        }
    }
    let mut reported: Vec<SocketAddr> = inner
        .trust
        .peer_addresses(peer)
        .unwrap_or_default()
        .iter()
        .filter_map(|a| a.parse().ok())
        .collect();
    reported.sort_by_key(|a| !is_tailscale(a));
    for a in reported {
        add(a);
    }
    out
}

fn is_tailscale(a: &SocketAddr) -> bool {
    matches!(a.ip(), std::net::IpAddr::V4(v4) if v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 64)
}

/// Ask a trusted peer for its addresses over `conn` and remember them.
pub(crate) async fn learn_addresses(inner: Arc<Inner>, conn: PeerConnection) {
    let peer = conn.peer_id();
    if !inner.trust.is_trusted(peer).unwrap_or(false) {
        return;
    }
    let run = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        write_envelope(
            &mut send,
            &pb::Envelope::new(Body::Ping(pb::Ping { nonce: 1 })),
        )
        .await
        .ok()?;
        let _ = send.finish();
        match read_envelope(&mut recv).await.ok()?.body {
            Some(Body::Pong(p)) => p.device,
            _ => None,
        }
    };
    if let Ok(Some(info)) = tokio::time::timeout(Duration::from_secs(10), run).await
        && !info.addresses.is_empty()
    {
        let addrs: Vec<String> = info
            .addresses
            .iter()
            .filter(|a| a.parse::<SocketAddr>().is_ok())
            .cloned()
            .collect();
        let _ = inner.trust.set_peer_addresses(peer, &addrs);
        tracing::debug!(peer = %peer.short(), ?addrs, "peer addresses");
    }
}

/// Get an open connection to `peer`, connecting if needed.
pub async fn connect_to(inner: &Arc<Inner>, peer: DeviceId) -> Result<PeerConnection, AgentError> {
    if let Some(c) = inner
        .connections
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&peer)
        .filter(|c| !c.is_closed())
        .cloned()
    {
        return Ok(c);
    }
    let addrs = candidates(inner, peer);
    if addrs.is_empty() {
        return Err(AgentError::Offline(format!(
            "{} has no known address (not discovered)",
            peer.short()
        )));
    }
    // Try all candidates concurrently; the first authenticated connection wins.
    let mut attempts = tokio::task::JoinSet::new();
    for addr in addrs.into_iter().take(MAX_PARALLEL_CONNECTS) {
        let ep = inner.endpoint.clone();
        attempts.spawn(async move { (addr, ep.connect(addr, Some(peer)).await) });
    }
    let mut last = None;
    while let Some(res) = attempts.join_next().await {
        match res {
            Ok((_, Ok(conn))) => {
                attempts.abort_all();
                let _ = inner
                    .trust
                    .touch(peer, Some(&conn.remote_addr().to_string()));
                tokio::spawn(serve_connection(inner.clone(), conn.clone()));
                tokio::spawn(learn_addresses(inner.clone(), conn.clone()));
                return Ok(conn);
            }
            Ok((addr, Err(e))) => {
                tracing::debug!(%addr, "connect failed: {e}");
                last = Some(e.to_string());
            }
            Err(e) => last = Some(e.to_string()),
        }
    }
    Err(AgentError::Offline(last.unwrap_or_default()))
}

/// Connect to an explicit address (manual connection, used for pairing).
pub async fn connect_addr(inner: &Arc<Inner>, addr: &str) -> Result<PeerConnection, AgentError> {
    let resolved: Vec<SocketAddr> = tokio::net::lookup_host(addr)
        .await
        .map_err(|e| AgentError::Invalid(format!("cannot resolve {addr}: {e}")))?
        .collect();
    let mut last = None;
    for a in resolved {
        match inner.endpoint.connect(a, None).await {
            Ok(conn) => {
                if conn.peer_id() == inner.device_id {
                    conn.close(b"self");
                    return Err(AgentError::Invalid("that address is this device".into()));
                }
                tokio::spawn(serve_connection(inner.clone(), conn.clone()));
                return Ok(conn);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(AgentError::Offline(
        last.map(|e| e.to_string())
            .unwrap_or_else(|| format!("{addr} did not resolve")),
    ))
}
