//! QUIC transport with mutually authenticated TLS 1.3.
//!
//! Both peers present their self-signed device certificate. The TLS layer only
//! proves possession of the private key belonging to the presented
//! certificate; *who* the peer is (its [`DeviceId`]) is then derived from the
//! certificate and authorized by the caller against the trust store.
//! Unknown peers can still complete the handshake so that pairing is possible,
//! but feature handlers must refuse them.

mod verifier;

use std::net::{Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use noosync_identity::{DeviceId, Identity, SAS_MATERIAL_LEN};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::pki_types::CertificateDer;

pub use quinn::{Connection, ConnectionError, RecvStream, SendStream, VarInt};

/// Server name used in the TLS ClientHello. Identity is not tied to it.
const SERVER_NAME: &str = "noosync.invalid";

#[derive(Debug, thiserror::Error)]
pub enum NetworkError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS configuration error: {0}")]
    Tls(#[from] rustls::Error),
    #[error("QUIC configuration error: {0}")]
    Config(String),
    #[error("could not start connection: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("connection failed: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("peer did not present a certificate")]
    NoPeerCertificate,
    #[error("connected to {actual} but expected {expected}")]
    UnexpectedPeer {
        expected: DeviceId,
        actual: DeviceId,
    },
    #[error("connection attempt timed out")]
    Timeout,
}

/// Transport tuning knobs.
#[derive(Debug, Clone)]
pub struct TransportOptions {
    pub idle_timeout: Duration,
    pub keep_alive: Duration,
    pub connect_timeout: Duration,
    pub max_concurrent_bidi_streams: u32,
}

impl Default for TransportOptions {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(30),
            keep_alive: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(10),
            max_concurrent_bidi_streams: 64,
        }
    }
}

/// Local QUIC endpoint acting as both client and server.
#[derive(Debug, Clone)]
pub struct Endpoint {
    inner: quinn::Endpoint,
    local_id: DeviceId,
    connect_timeout: Duration,
}

/// An established, mutually authenticated connection.
#[derive(Debug, Clone)]
pub struct PeerConnection {
    conn: quinn::Connection,
    peer_id: DeviceId,
}

impl Endpoint {
    /// Bind to `port` on all interfaces (dual-stack when IPv6 is available).
    pub fn bind(
        identity: &Identity,
        port: u16,
        opts: &TransportOptions,
    ) -> Result<Self, NetworkError> {
        let server_config = server_config(identity, opts)?;
        // Windows: a dual-stack socket fails to send to IPv4-mapped peers
        // when UDP segmentation offload is used (`WSAEADDRNOTAVAIL`, 10049,
        // observed on Windows 11 build 26300), so no IPv4 peer could ever be
        // answered. Bind IPv4 there; LAN and Tailscale peers are IPv4.
        let v4: SocketAddr = (std::net::Ipv4Addr::UNSPECIFIED, port).into();
        if cfg!(windows) {
            let inner = quinn::Endpoint::server(server_config, v4)?;
            let mut ep = Self {
                inner,
                local_id: identity.device_id(),
                connect_timeout: opts.connect_timeout,
            };
            ep.inner
                .set_default_client_config(client_config(identity, opts)?);
            return Ok(ep);
        }
        let v6: SocketAddr = (Ipv6Addr::UNSPECIFIED, port).into();
        let inner = match quinn::Endpoint::server(server_config.clone(), v6) {
            Ok(ep) => ep,
            Err(e) => {
                tracing::debug!("IPv6 bind failed ({e}); falling back to IPv4");
                quinn::Endpoint::server(server_config, v4)?
            }
        };
        let mut ep = Self {
            inner,
            local_id: identity.device_id(),
            connect_timeout: opts.connect_timeout,
        };
        ep.inner
            .set_default_client_config(client_config(identity, opts)?);
        Ok(ep)
    }

    pub fn local_addr(&self) -> Result<SocketAddr, NetworkError> {
        Ok(self.inner.local_addr()?)
    }

    pub fn local_id(&self) -> DeviceId {
        self.local_id
    }

    /// Connect to `addr`. When `expected` is given, a different peer identity
    /// is treated as an error (protects against spoofed discovery records).
    pub async fn connect(
        &self,
        addr: SocketAddr,
        expected: Option<DeviceId>,
    ) -> Result<PeerConnection, NetworkError> {
        let connecting = self.inner.connect(addr, SERVER_NAME)?;
        let conn = tokio::time::timeout(self.connect_timeout, connecting)
            .await
            .map_err(|_| NetworkError::Timeout)??;
        let peer = PeerConnection::from_quinn(conn)?;
        if let Some(expected) = expected
            && peer.peer_id != expected
        {
            peer.close(b"unexpected peer");
            return Err(NetworkError::UnexpectedPeer {
                expected,
                actual: peer.peer_id,
            });
        }
        Ok(peer)
    }

    /// Wait for the next incoming connection attempt. `None` once closed.
    pub async fn accept(&self) -> Option<quinn::Incoming> {
        self.inner.accept().await
    }

    /// Complete the handshake for an incoming attempt.
    pub async fn complete(
        &self,
        incoming: quinn::Incoming,
    ) -> Result<PeerConnection, NetworkError> {
        let conn = tokio::time::timeout(self.connect_timeout, incoming)
            .await
            .map_err(|_| NetworkError::Timeout)??;
        PeerConnection::from_quinn(conn)
    }

    /// Close all connections and stop accepting.
    pub fn close(&self) {
        self.inner.close(VarInt::from_u32(0), b"shutdown");
    }

    pub async fn wait_idle(&self) {
        self.inner.wait_idle().await;
    }
}

impl PeerConnection {
    fn from_quinn(conn: quinn::Connection) -> Result<Self, NetworkError> {
        let peer_id = conn
            .peer_identity()
            .and_then(|any| any.downcast::<Vec<CertificateDer<'static>>>().ok())
            .and_then(|certs| {
                certs
                    .first()
                    .map(|c| DeviceId::from_certificate(c.as_ref()))
            })
            .ok_or(NetworkError::NoPeerCertificate)?;
        Ok(Self { conn, peer_id })
    }

    pub fn peer_id(&self) -> DeviceId {
        self.peer_id
    }

    /// Remote address with IPv4-mapped IPv6 addresses converted back to IPv4.
    pub fn remote_addr(&self) -> SocketAddr {
        let a = self.conn.remote_address();
        SocketAddr::new(a.ip().to_canonical(), a.port())
    }

    /// The pairing short authentication string for this TLS session and
    /// pairing attempt (`context` is the attempt's nonce).
    pub fn pairing_code(&self, context: &[u8]) -> Result<String, NetworkError> {
        let mut material = [0u8; SAS_MATERIAL_LEN];
        self.conn
            .export_keying_material(&mut material, noosync_identity::PAIRING_SAS_LABEL, context)
            .map_err(|_| NetworkError::Config("TLS exporter unavailable".into()))?;
        Ok(noosync_identity::pairing_code(&material))
    }

    pub async fn open_bi(&self) -> Result<(SendStream, RecvStream), NetworkError> {
        Ok(self.conn.open_bi().await?)
    }

    pub async fn accept_bi(&self) -> Result<(SendStream, RecvStream), NetworkError> {
        Ok(self.conn.accept_bi().await?)
    }

    pub fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }

    pub fn close(&self, reason: &[u8]) {
        self.conn.close(VarInt::from_u32(0), reason);
    }

    pub async fn closed(&self) -> ConnectionError {
        self.conn.closed().await
    }

    /// Smoothed round-trip time estimate.
    pub fn rtt(&self) -> Duration {
        self.conn.rtt()
    }

    pub fn raw(&self) -> &quinn::Connection {
        &self.conn
    }
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn transport(opts: &TransportOptions) -> Result<Arc<quinn::TransportConfig>, NetworkError> {
    let mut t = quinn::TransportConfig::default();
    t.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(opts.idle_timeout)
            .map_err(|e| NetworkError::Config(e.to_string()))?,
    ));
    t.keep_alive_interval(Some(opts.keep_alive));
    t.max_concurrent_bidi_streams(VarInt::from_u32(opts.max_concurrent_bidi_streams));
    t.max_concurrent_uni_streams(VarInt::from_u32(0));
    // Larger windows than the defaults so a single stream can fill a LAN link.
    t.stream_receive_window(VarInt::from_u32(8 * 1024 * 1024));
    t.receive_window(VarInt::from_u32(32 * 1024 * 1024));
    t.send_window(32 * 1024 * 1024);
    // Congestion control: BBR by default; `NOOSYNC_CONGESTION=cubic|newreno`
    // overrides it. Wi-Fi loses packets for reasons other than congestion and
    // loss-based Cubic keeps halving its rate there. Measured on a real
    // Wi-Fi LAN (Ubuntu -> Windows 11, same 256 MiB file, 3 alternating runs
    // each): Cubic 33.7-35.5 s, BBR 21.8-22.7 s (docs/performance/RESULTS.md).
    match std::env::var("NOOSYNC_CONGESTION").as_deref() {
        Ok("cubic") => {}
        Ok("newreno") => {
            t.congestion_controller_factory(Arc::new(quinn::congestion::NewRenoConfig::default()));
        }
        _ => {
            t.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
        }
    }
    Ok(Arc::new(t))
}

fn server_config(
    identity: &Identity,
    opts: &TransportOptions,
) -> Result<quinn::ServerConfig, NetworkError> {
    let provider = provider();
    let verifier = Arc::new(verifier::PeerCertVerifier::new(&provider));
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.certificate()], identity.private_key())?;
    tls.alpn_protocols = vec![noosync_protocol::ALPN.to_vec()];
    let quic = QuicServerConfig::try_from(tls).map_err(|e| NetworkError::Config(e.to_string()))?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(quic));
    cfg.transport_config(transport(opts)?);
    Ok(cfg)
}

fn client_config(
    identity: &Identity,
    opts: &TransportOptions,
) -> Result<quinn::ClientConfig, NetworkError> {
    let provider = provider();
    let verifier = Arc::new(verifier::PeerCertVerifier::new(&provider));
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.certificate()], identity.private_key())?;
    tls.alpn_protocols = vec![noosync_protocol::ALPN.to_vec()];
    let quic = QuicClientConfig::try_from(tls).map_err(|e| NetworkError::Config(e.to_string()))?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(quic));
    cfg.transport_config(transport(opts)?);
    Ok(cfg)
}

#[cfg(test)]
mod tests;
