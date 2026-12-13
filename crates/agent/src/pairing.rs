//! Mutually confirmed pairing using a short authentication string.
//!
//! 1. The initiator opens a stream and sends `PairRequest`.
//! 2. Both agents derive the 6-digit code from the TLS exporter of *this*
//!    connection and ask their local user to compare it with the other screen.
//! 3. Each side sends its `PairDecision`; trust is stored only if both accept.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noosync_identity::DeviceId;
use noosync_ipc::{Event, PairPrompt};
use noosync_network::{PeerConnection, RecvStream, SendStream};
use noosync_permissions::CapabilitySet;
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use tokio::sync::oneshot;

use crate::util::clean_name;
use crate::{AgentError, Inner};

/// How long a user has to confirm the code.
pub const DECISION_TIMEOUT: Duration = Duration::from_secs(60);
/// Incoming pair requests allowed per minute (all peers combined).
const MAX_REQUESTS_PER_MINUTE: usize = 10;
/// Simultaneously pending incoming requests.
const MAX_PENDING_INCOMING: usize = 3;

struct Pending {
    prompt: PairPrompt,
    decide: oneshot::Sender<bool>,
}

#[derive(Default)]
pub struct PairingState {
    pending: Mutex<HashMap<String, Pending>>,
    recent: Mutex<Vec<Instant>>,
}

impl PairingState {
    pub fn prompts(&self) -> Vec<PairPrompt> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|p| p.prompt.clone())
            .collect()
    }

    /// Deliver the local user's decision. Returns false for unknown IDs.
    pub fn decide(&self, pair_id: &str, accept: bool) -> bool {
        let p = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(pair_id);
        match p {
            Some(p) => p.decide.send(accept).is_ok(),
            None => false,
        }
    }

    fn insert(&self, prompt: PairPrompt) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(prompt.pair_id.clone(), Pending { prompt, decide: tx });
        rx
    }

    fn remove(&self, pair_id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(pair_id);
    }

    /// Rate limit for incoming requests; also refuses duplicates per device.
    fn admit(&self, peer: DeviceId) -> bool {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let incoming = pending
            .values()
            .filter(|p| !p.prompt.initiated_locally)
            .count();
        let dup = pending
            .values()
            .any(|p| p.prompt.device_id == peer.to_string());
        drop(pending);
        if incoming >= MAX_PENDING_INCOMING || dup {
            return false;
        }
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        recent.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if recent.len() >= MAX_REQUESTS_PER_MINUTE {
            return false;
        }
        recent.push(now);
        true
    }
}

async fn wait_decision(rx: oneshot::Receiver<bool>) -> bool {
    matches!(
        tokio::time::timeout(DECISION_TIMEOUT, rx).await,
        Ok(Ok(true))
    )
}

async fn read_decision(recv: &mut RecvStream) -> Result<pb::PairDecision, AgentError> {
    let env = tokio::time::timeout(
        DECISION_TIMEOUT + Duration::from_secs(30),
        read_envelope(recv),
    )
    .await
    .map_err(|_| AgentError::Timeout("peer pairing decision"))??;
    match env.body {
        Some(Body::PairDecision(d)) => Ok(d),
        Some(Body::Error(e)) => Err(AgentError::Peer {
            code: pb::ErrorCode::try_from(e.code).unwrap_or(pb::ErrorCode::Unspecified),
            message: e.message,
        }),
        _ => Err(AgentError::Invalid("unexpected pairing message".into())),
    }
}

fn finish(inner: &Inner, pair_id: &str, peer: DeviceId, result: Result<String, String>) {
    let (success, message) = match result {
        Ok(name) => (true, format!("paired with {name}")),
        Err(m) => (false, m),
    };
    if !success {
        let _ = inner.trust.audit(Some(peer), "pairing_failed", &message);
    }
    inner.emit(Event::PairFinished {
        pair_id: pair_id.to_string(),
        device_id: peer.to_string(),
        success,
        message,
    });
    inner.emit(Event::DevicesChanged);
}

/// Store trust when both sides accepted.
fn conclude(
    inner: &Inner,
    conn: &PeerConnection,
    remote: &pb::PairDecision,
) -> Result<String, String> {
    let peer = conn.peer_id();
    let name = clean_name(remote.device.as_ref().map_or("", |d| d.name.as_str()));
    inner
        .trust
        .add_paired(peer, &name, CapabilitySet::default_after_pairing())
        .map_err(|e| e.to_string())?;
    // Remember where the peer can be reached. QUIC uses one socket for
    // both directions, so the remote port is the peer's listening port.
    let _ = inner
        .trust
        .touch(peer, Some(&conn.remote_addr().to_string()));
    Ok(name)
}

async fn send_decision(inner: &Inner, send: &mut SendStream, accepted: bool) -> Result<(), String> {
    write_envelope(
        send,
        &pb::Envelope::new(Body::PairDecision(pb::PairDecision {
            accepted,
            device: Some(inner.local_info()),
            reason: String::new(),
        })),
    )
    .await
    .map_err(|e| e.to_string())?;
    let _ = send.finish();
    Ok(())
}

/// Wait for both the local user's decision and the peer's message. Whichever
/// arrives first is honoured: a rejection (or error) from the peer withdraws
/// the local prompt immediately.
async fn negotiate(
    inner: &Inner,
    conn: &PeerConnection,
    mut send: SendStream,
    mut recv: RecvStream,
    pair_id: &str,
    local_rx: oneshot::Receiver<bool>,
) -> Result<String, String> {
    let remote_fut = read_decision(&mut recv);
    tokio::pin!(remote_fut);
    let local_fut = wait_decision(local_rx);
    tokio::pin!(local_fut);
    let remote = tokio::select! {
        local = &mut local_fut => {
            inner.pairing.remove(pair_id);
            send_decision(inner, &mut send, local).await?;
            if !local {
                return Err("pairing rejected on this device".into());
            }
            remote_fut.await.map_err(|e| e.to_string())?
        }
        remote = &mut remote_fut => {
            match remote {
                Ok(d) if d.accepted => {
                    let local = local_fut.await;
                    inner.pairing.remove(pair_id);
                    send_decision(inner, &mut send, local).await?;
                    if !local {
                        return Err("pairing rejected on this device".into());
                    }
                    d
                }
                other => {
                    inner.pairing.remove(pair_id);
                    let _ = send_decision(inner, &mut send, false).await;
                    return Err(match other {
                        Ok(d) if !d.reason.is_empty() => format!("rejected by the other device: {}", d.reason),
                        Ok(_) => "pairing rejected on the other device".into(),
                        Err(e) => e.to_string(),
                    });
                }
            }
        }
    };
    if !remote.accepted {
        return Err("pairing rejected on the other device".into());
    }
    conclude(inner, conn, &remote)
}

/// Initiator side. Returns as soon as the code is known; completes in the background.
pub async fn initiate(inner: &Arc<Inner>, conn: PeerConnection) -> Result<PairPrompt, AgentError> {
    let peer = conn.peer_id();
    if !inner.trust.policy().device_allowed(&peer.to_string()) {
        return Err(AgentError::Invalid(format!(
            "this computer's policy does not allow pairing with {}",
            peer.short()
        )));
    }
    let nonce = noosync_core::util::random_bytes::<16>()?;
    let code = conn.pairing_code(&nonce)?;
    let (mut send, recv) = conn.open_bi().await?;
    write_envelope(
        &mut send,
        &pb::Envelope::new(Body::PairRequest(pb::PairRequest {
            device: Some(inner.local_info()),
            nonce: nonce.to_vec(),
        })),
    )
    .await?;
    let prompt = PairPrompt {
        pair_id: noosync_core::util::random_id()?,
        device_id: peer.to_string(),
        device_name: discovered_name(inner, peer),
        code,
        initiated_locally: true,
        remote_addr: conn.remote_addr().to_string(),
    };
    let rx = inner.pairing.insert(prompt.clone());
    inner.emit(Event::PairRequested(prompt.clone()));
    let inner2 = inner.clone();
    let pair_id = prompt.pair_id.clone();
    tokio::spawn(async move {
        let result = negotiate(&inner2, &conn, send, recv, &pair_id, rx).await;
        finish(&inner2, &pair_id, peer, result);
    });
    Ok(prompt)
}

fn discovered_name(inner: &Inner, peer: DeviceId) -> String {
    if let Some(a) = inner
        .discovered
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&peer)
    {
        return clean_name(&a.name);
    }
    inner
        .trust
        .get(peer)
        .ok()
        .flatten()
        .map(|d| d.name)
        .unwrap_or_else(|| format!("Device {}", peer.short()))
}

/// Responder side, for a `PairRequest` stream.
pub async fn respond(
    inner: Arc<Inner>,
    conn: PeerConnection,
    mut send: SendStream,
    recv: RecvStream,
    req: pb::PairRequest,
) -> Result<(), AgentError> {
    let peer = conn.peer_id();
    if req.nonce.len() != 16 {
        write_envelope(
            &mut send,
            &pb::Envelope::error(pb::ErrorCode::BadRequest, "pairing nonce missing"),
        )
        .await?;
        let _ = send.finish();
        return Ok(());
    }
    if !inner.trust.policy().device_allowed(&peer.to_string()) {
        inner
            .trust
            .audit(Some(peer), "pairing_refused_by_policy", "")?;
        write_envelope(
            &mut send,
            &pb::Envelope::error(
                pb::ErrorCode::Policy,
                "this device is not on the other computer's allowed list",
            ),
        )
        .await?;
        let _ = send.finish();
        return Ok(());
    }
    if !inner.pairing.admit(peer) {
        inner.trust.audit(Some(peer), "pairing_rate_limited", "")?;
        write_envelope(
            &mut send,
            &pb::Envelope::error(pb::ErrorCode::RateLimited, "too many pairing requests"),
        )
        .await?;
        let _ = send.finish();
        return Ok(());
    }
    let prompt = PairPrompt {
        pair_id: noosync_core::util::random_id()?,
        device_id: peer.to_string(),
        device_name: clean_name(req.device.as_ref().map_or("", |d| d.name.as_str())),
        code: conn.pairing_code(&req.nonce)?,
        initiated_locally: false,
        remote_addr: conn.remote_addr().to_string(),
    };
    inner
        .trust
        .audit(Some(peer), "pairing_requested", &prompt.remote_addr)?;
    let rx = inner.pairing.insert(prompt.clone());
    inner.emit(Event::PairRequested(prompt.clone()));
    let result = negotiate(&inner, &conn, send, recv, &prompt.pair_id, rx).await;
    finish(&inner, &prompt.pair_id, peer, result);
    Ok(())
}
