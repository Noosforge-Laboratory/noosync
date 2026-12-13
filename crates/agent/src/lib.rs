//! The Noosync background agent.
//!
//! The agent owns the device identity, the trust store, the QUIC endpoint,
//! discovery and all feature modules. Local clients (desktop app, CLI) talk
//! to it exclusively through the authenticated local API in `noosync-ipc`;
//! remote devices talk to it exclusively through authenticated QUIC.
//!
//! Feature modules are started on demand: nothing transfer-related runs
//! until a transfer is requested or offered.

mod audio;
mod connections;
mod error;
mod handler;
mod kvm;
mod links;
mod netwatch;
mod pairing;
mod progress;
mod remote;
mod transfers;
mod util;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use noosync_core::{Config, Db, Paths};
use noosync_discovery::{Advertisement, Announcement, Discovery, DiscoveryEvent};
use noosync_identity::{DeviceId, Identity};
use noosync_ipc::Event;
use noosync_network::{Endpoint, PeerConnection, TransportOptions};
use noosync_permissions::TrustStore;
use noosync_transfer::TransferStore;
use tokio::sync::{Notify, broadcast, mpsc};

pub use error::AgentError;

/// Options for starting an agent (all optional overrides of `config.toml`).
#[derive(Debug, Clone)]
pub struct AgentOptions {
    pub paths: Paths,
    pub port: Option<u16>,
    pub discovery: Option<bool>,
    pub device_name: Option<String>,
    pub transport: TransportOptions,
    /// Input backend override (tests use the mock platform).
    pub input: Option<InputPlatform>,
    /// Screen capture override (tests use a test pattern).
    pub screen: Option<ScreenSource>,
}

/// A screen capture platform shared with the agent.
#[derive(Clone)]
pub struct ScreenSource(pub Arc<dyn noosync_screen::ScreenPlatform>);

impl std::fmt::Debug for ScreenSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.name())
    }
}

/// An input platform shared with the agent.
#[derive(Clone)]
pub struct InputPlatform(pub Arc<dyn noosync_input::Platform>);

impl std::fmt::Debug for InputPlatform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.name())
    }
}

impl AgentOptions {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            port: None,
            discovery: None,
            device_name: None,
            transport: TransportOptions::default(),
            input: None,
            screen: None,
        }
    }
}

/// Handle to a running agent. Cloning is cheap.
#[derive(Clone)]
pub struct Agent {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("device_id", &self.inner.device_id)
            .finish()
    }
}

pub(crate) struct Inner {
    pub paths: Paths,
    /// The user's settings as stored; read them through [`Inner::cfg`],
    /// which applies the organisation policy.
    pub config: RwLock<Config>,
    pub policy: Option<noosync_core::LoadedPolicy>,
    pub device_id: DeviceId,
    pub endpoint: Endpoint,
    pub trust: TrustStore,
    pub transfers: TransferStore,
    pub events: broadcast::Sender<Event>,
    pub discovered: Mutex<HashMap<DeviceId, Announcement>>,
    pub connections: Mutex<HashMap<DeviceId, PeerConnection>>,
    pub pairing: pairing::PairingState,
    pub transfer_state: transfers::TransferState,
    pub kvm: kvm::KvmState,
    pub remote: remote::RemoteState,
    pub links: links::LinkStore,
    pub audio: audio::AudioState,
    pub progress: progress::ProgressRegistry,
    pub discovery: Mutex<Option<Discovery>>,
    pub started: Instant,
    pub shutdown: Notify,
    pub ipc_socket_inode: Mutex<Option<u64>>,
}

impl Agent {
    /// Start the agent: identity, database, QUIC endpoint and (optionally) discovery.
    pub async fn start(opts: AgentOptions) -> Result<Self, AgentError> {
        let paths = opts.paths.clone();
        paths.ensure()?;
        let mut config = Config::load_or_create(&paths)?;
        if let Some(p) = opts.port {
            config.listen_port = p;
        }
        if let Some(d) = opts.discovery {
            config.discovery_enabled = d;
        }
        if let Some(n) = opts.device_name.clone() {
            config.device_name = n;
        }
        let identity = Identity::load_or_generate(&paths.identity_dir())?;
        let db = Db::open(&paths.database_file())?;
        // An unreadable policy stops the agent: running unrestricted when an
        // administrator meant to restrict it would be worse than not running.
        let policy = noosync_core::Policy::load(&paths.policy_file)?;
        if let Some(p) = &policy {
            tracing::info!(
                path = %p.path.display(),
                rules = %p.policy.summary().join("; "),
                "organisation policy in force"
            );
        }
        let trust = TrustStore::new(db.clone())?.with_policy(
            policy
                .as_ref()
                .map(|p| p.policy.clone())
                .unwrap_or_default(),
        );
        let transfers = TransferStore::new(db)?;
        let endpoint = Endpoint::bind(&identity, config.listen_port, &opts.transport)?;
        let (events, _) = broadcast::channel(1024);
        let max_active = config.transfer.max_active_transfers;
        let input_platform: Arc<dyn noosync_input::Platform> = match opts.input.clone() {
            Some(p) => p.0,
            None => Arc::from(noosync_input::platform(&paths.data_dir)),
        };
        let screen_platform: Arc<dyn noosync_screen::ScreenPlatform> = match opts.screen.clone() {
            Some(s) => s.0,
            None => Arc::from(noosync_screen::platform(&paths.data_dir)),
        };
        let inner = Arc::new(Inner {
            paths,
            config: RwLock::new(config),
            policy,
            device_id: identity.device_id(),
            endpoint,
            trust,
            transfers,
            events,
            discovered: Mutex::default(),
            connections: Mutex::default(),
            pairing: pairing::PairingState::default(),
            transfer_state: transfers::TransferState::new(max_active),
            kvm: kvm::KvmState::new(input_platform),
            remote: remote::RemoteState::new(screen_platform),
            links: links::LinkStore::default(),
            audio: audio::AudioState::new(noosync_audio::platform()),
            progress: progress::ProgressRegistry::default(),
            discovery: Mutex::default(),
            started: Instant::now(),
            shutdown: Notify::new(),
            ipc_socket_inode: Mutex::new(None),
        });
        let agent = Self { inner };
        tracing::info!(
            device_id = %agent.inner.device_id,
            addr = %agent.inner.endpoint.local_addr()?,
            "agent started"
        );
        tokio::spawn(connections::accept_loop(agent.inner.clone()));
        tokio::spawn(progress::reporter(agent.inner.clone()));
        tokio::spawn(netwatch::run(agent.inner.clone()));
        if agent.inner.cfg().discovery_enabled {
            agent.inner.start_discovery()?;
        }
        transfers::resume_interrupted(&agent.inner);
        kvm::reconfigure(&agent.inner);
        audio::resume(&agent.inner);
        Ok(agent)
    }

    pub fn device_id(&self) -> DeviceId {
        self.inner.device_id
    }

    pub fn port(&self) -> u16 {
        self.inner
            .endpoint
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(0)
    }

    pub fn paths(&self) -> &Paths {
        &self.inner.paths
    }

    /// Handle one local API request (also used by in-process tests).
    pub async fn request(
        &self,
        req: noosync_ipc::Request,
    ) -> Result<noosync_ipc::ResponseData, String> {
        handler::handle(&self.inner, req)
            .await
            .map_err(|e| e.to_string())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// Serve a dedicated local session (also used by in-process tests).
    pub async fn attach(&self, request: noosync_ipc::AttachRequest, io: noosync_ipc::LocalIo) {
        remote::attach(self.inner.clone(), request, io).await;
    }

    /// Serve the local API until shutdown is requested.
    pub async fn serve_ipc(&self) -> Result<(), AgentError> {
        let listener = noosync_ipc::Listener::bind(&self.inner.paths)?;
        let token = noosync_ipc::load_or_create_token(&self.inner.paths.ipc_token_file())?;
        tracing::info!(address = listener.address(), "local API listening");
        *self
            .inner
            .ipc_socket_inode
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = listener.socket_inode();
        let handler = Arc::new(handler::IpcHandler(self.inner.clone()));
        tokio::select! {
            r = listener.run(handler, token) => r.map_err(AgentError::from),
            () = self.inner.shutdown.notified() => Ok(()),
        }
    }

    /// Resolves when a client requested shutdown.
    pub async fn wait_shutdown_request(&self) {
        self.inner.shutdown.notified().await;
    }

    /// Stop networking and discovery.
    pub async fn shutdown(&self) {
        self.inner.transfer_state.shutdown_all();
        // Let transfer tasks notify peers and record their state.
        for _ in 0..40 {
            if self.inner.transfer_state.outgoing_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        if let Some(d) = self
            .inner
            .discovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            d.shutdown();
        }
        self.inner.endpoint.close();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.inner.endpoint.wait_idle(),
        )
        .await;
        self.remove_own_socket();
    }

    #[cfg(unix)]
    fn remove_own_socket(&self) {
        use std::os::unix::fs::MetadataExt;
        let ours = *self
            .inner
            .ipc_socket_inode
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let sock = self.inner.paths.ipc_socket();
        if let (Some(ino), Ok(meta)) = (ours, std::fs::metadata(&sock))
            && meta.ino() == ino
        {
            let _ = std::fs::remove_file(sock);
        }
    }

    #[cfg(not(unix))]
    fn remove_own_socket(&self) {}
}

impl Inner {
    /// The effective configuration: the user's settings with the
    /// organisation policy applied.
    pub fn cfg(&self) -> Config {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match &self.policy {
            Some(p) => p.policy.apply(cfg),
            None => cfg,
        }
    }

    pub fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub fn local_info(&self) -> noosync_protocol::pb::DeviceInfo {
        noosync_protocol::pb::DeviceInfo {
            name: self.cfg().device_name,
            agent_version: noosync_core::VERSION.to_string(),
            platform: noosync_protocol::current_platform().to_string(),
            features: noosync_permissions::Capability::Transfer.bit(),
            addresses: self.reachable_addresses(),
        }
    }

    /// Every non-loopback address of this machine with the QUIC port: LAN,
    /// Tailscale (100.64.0.0/10) and other VPNs.
    pub fn reachable_addresses(&self) -> Vec<String> {
        let Ok(port) = self.endpoint.local_addr().map(|a| a.port()) else {
            return Vec::new();
        };
        let Ok(ifs) = if_addrs::get_if_addrs() else {
            return Vec::new();
        };
        let mut out: Vec<String> = ifs
            .iter()
            .map(|i| i.ip())
            .filter(|ip| match ip {
                std::net::IpAddr::V4(v4) => {
                    !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified()
                }
                // The Windows agent binds IPv4 only; elsewhere keep global v6.
                std::net::IpAddr::V6(v6) => {
                    !cfg!(windows) && !v6.is_loopback() && (v6.segments()[0] & 0xe000) == 0x2000
                }
            })
            .map(|ip| std::net::SocketAddr::new(ip, port).to_string())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    pub fn start_discovery(self: &Arc<Self>) -> Result<(), AgentError> {
        let cfg = self.cfg();
        let (tx, mut rx) = mpsc::channel(64);
        let ad = Advertisement {
            device_id: self.device_id,
            name: cfg.device_name,
            port: self.endpoint.local_addr()?.port(),
            version: noosync_core::VERSION.to_string(),
            platform: noosync_protocol::current_platform().to_string(),
        };
        let discovery = Discovery::start(&ad, tx)?;
        let old = self
            .discovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(discovery);
        drop(old);
        let inner = self.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                match ev {
                    DiscoveryEvent::Found(ann) => {
                        tracing::debug!(device = %ann.device_id.short(), name = %ann.name, "discovered");
                        let addr = ann
                            .addresses
                            .first()
                            .map(|ip| std::net::SocketAddr::new(*ip, ann.port).to_string());
                        if inner.trust.is_trusted(ann.device_id).unwrap_or(false) {
                            let _ = inner.trust.touch(ann.device_id, addr.as_deref());
                        }
                        inner
                            .discovered
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(ann.device_id, ann);
                    }
                    DiscoveryEvent::Lost(id) => {
                        inner
                            .discovered
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&id);
                    }
                }
                inner.emit(Event::DevicesChanged);
            }
        });
        Ok(())
    }
}
