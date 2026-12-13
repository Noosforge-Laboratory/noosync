//! Local API request handling.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use noosync_identity::DeviceId;
use noosync_ipc::{
    API_VERSION, AuditEntry, DeviceEntry, Event, PeerTarget, Request, ResponseData, SettingsUpdate,
    StatusInfo,
};
use noosync_permissions::{Capability, CapabilitySet};
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use tokio::sync::broadcast;

use crate::{AgentError, Inner};

pub struct IpcHandler(pub Arc<Inner>);

impl noosync_ipc::Handler for IpcHandler {
    async fn handle(&self, request: Request) -> Result<ResponseData, String> {
        handle(&self.0, request).await.map_err(|e| e.to_string())
    }

    fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.0.events.subscribe()
    }

    async fn attach(&self, request: noosync_ipc::AttachRequest, io: noosync_ipc::LocalIo) {
        crate::remote::attach(self.0.clone(), request, io).await;
    }
}

fn parse_id(s: &str) -> Result<DeviceId, AgentError> {
    s.parse()
        .map_err(|_| AgentError::Invalid(format!("invalid device ID {s:?}")))
}

pub async fn handle(inner: &Arc<Inner>, req: Request) -> Result<ResponseData, AgentError> {
    Ok(match req {
        Request::Status => ResponseData::Status(status(inner)),
        Request::ListDevices => ResponseData::Devices {
            devices: devices(inner)?,
        },
        Request::Pair { target } => {
            let conn = match target {
                PeerTarget::Device { device_id } => {
                    let id = parse_id(&device_id)?;
                    crate::connections::connect_to(inner, id).await?
                }
                PeerTarget::Address { addr } => {
                    crate::connections::connect_addr(inner, &addr).await?
                }
            };
            ResponseData::PairStarted(crate::pairing::initiate(inner, conn).await?)
        }
        Request::PairDecision { pair_id, accept } => {
            if !inner.pairing.decide(&pair_id, accept) {
                return Err(AgentError::Invalid("no such pending pairing".into()));
            }
            ResponseData::Done
        }
        Request::Revoke { device_id } => {
            let id = parse_id(&device_id)?;
            if !inner.trust.revoke(id)? {
                return Err(AgentError::NotPaired(id.short()));
            }
            inner.kvm.drop_controller(id);
            inner.remote.disconnect(id);
            // Drop any live connection so revocation takes effect immediately.
            if let Some(c) = inner
                .connections
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id)
            {
                c.close(b"revoked");
            }
            inner.emit(Event::DevicesChanged);
            ResponseData::Done
        }
        Request::SetOwnDevice { device_id, enabled } => {
            let id = parse_id(&device_id)?;
            if !inner.trust.set_own(id, enabled)? {
                return Err(AgentError::NotPaired(id.short()));
            }
            if let Some(d) = inner.trust.get(id)? {
                capabilities_changed(inner, id, d.capabilities);
            }
            inner.emit(Event::DevicesChanged);
            ResponseData::Done
        }
        Request::SetAutoAccept { device_id, enabled } => {
            let id = parse_id(&device_id)?;
            if !inner.trust.set_auto_accept(id, enabled)? {
                return Err(AgentError::NotPaired(id.short()));
            }
            inner
                .trust
                .audit(Some(id), "auto_accept", &enabled.to_string())?;
            inner.emit(Event::DevicesChanged);
            ResponseData::Done
        }
        Request::SetAlias { device_id, alias } => {
            let id = parse_id(&device_id)?;
            let alias = alias
                .filter(|a| !a.trim().is_empty())
                .map(|a| crate::util::clean_name(&a));
            if !inner.trust.set_alias(id, alias.as_deref())? {
                return Err(AgentError::NotPaired(id.short()));
            }
            inner.emit(Event::DevicesChanged);
            ResponseData::Done
        }
        Request::SetCapabilities {
            device_id,
            capabilities,
        } => {
            let id = parse_id(&device_id)?;
            let caps = capabilities
                .iter()
                .map(|c| c.parse::<Capability>())
                .collect::<Result<CapabilitySet, _>>()
                .map_err(AgentError::Invalid)?;
            if !inner.trust.set_capabilities(id, caps)? {
                return Err(AgentError::NotPaired(id.short()));
            }
            inner.trust.audit(
                Some(id),
                "capabilities",
                &caps.iter().map(|c| c.name()).collect::<Vec<_>>().join(","),
            )?;
            capabilities_changed(inner, id, caps);
            inner.emit(Event::DevicesChanged);
            ResponseData::Done
        }
        Request::KvmStatus => ResponseData::Kvm(inner.kvm_info()),
        Request::SendLink {
            device_id,
            url,
            title,
        } => {
            let id = parse_id(&device_id)?;
            crate::links::send(inner, id, &url, title).await?;
            ResponseData::Done
        }
        Request::AudioStatus => ResponseData::Audio(inner.audio_info()),
        Request::AudioListen { device_id, on } => {
            let id = parse_id(&device_id)?;
            crate::audio::set_listening(inner, id, on).await?;
            ResponseData::Audio(inner.audio_info())
        }
        Request::Links => ResponseData::Links {
            links: inner.links.list(),
        },
        Request::DismissLink { id } => {
            inner.links.dismiss(&id);
            ResponseData::Done
        }
        Request::RemoteStatus => ResponseData::Remote(inner.remote_info()),
        Request::RemoteDecision { request_id, accept } => {
            if !inner.remote.decide(&request_id, accept) {
                return Err(AgentError::Invalid("no such pending request".into()));
            }
            ResponseData::Done
        }
        Request::RemoteDisconnect { device_id } => {
            let id = parse_id(&device_id)?;
            if !inner.remote.disconnect(id) {
                return Err(AgentError::Invalid(
                    "no remote session with that device".into(),
                ));
            }
            ResponseData::Done
        }
        Request::SendCopiedLink { device_id } => {
            let id = parse_id(&device_id)?;
            let text = crate::kvm::last_copied_text(inner).unwrap_or_default();
            let Some(url) = crate::links::validate_url(&text) else {
                return Err(AgentError::Invalid(
                    "copy a web address first (in the browser: Ctrl+L, then Ctrl+C)".into(),
                ));
            };
            crate::links::send(inner, id, &url, None).await?;
            ResponseData::Done
        }
        Request::SendText { device_id, text } => {
            let id = parse_id(&device_id)?;
            crate::kvm::send_text(inner, id, text)?;
            ResponseData::Done
        }
        Request::RemoteResetScreens => {
            for f in ["screencast-all.token", "screencast.token"] {
                let p = inner.paths.data_dir.join(f);
                if p.exists() {
                    std::fs::remove_file(&p)?;
                }
            }
            inner.trust.audit(None, "remote_screens_reset", "")?;
            ResponseData::Done
        }
        Request::RemoteConfigure {
            ask,
            max_fps,
            bitrate_kbps,
        } => {
            if ask == Some(false) && inner.trust.policy().require_remote_approval {
                return Err(policy_locked(inner, "remote sessions always ask"));
            }
            {
                let mut cfg = inner.config.write().unwrap_or_else(|e| e.into_inner());
                if let Some(a) = ask {
                    cfg.remote.ask = a;
                }
                if let Some(f) = max_fps {
                    cfg.remote.max_fps = f;
                }
                if let Some(b) = bitrate_kbps {
                    cfg.remote.bitrate_kbps = b;
                }
                cfg.remote = cfg.remote.clone().sanitized();
                cfg.save(&inner.paths.config_file())?;
            }
            inner.remote_changed();
            ResponseData::Remote(inner.remote_info())
        }
        Request::KvmConfigure {
            enabled,
            place,
            unplace,
            clipboard,
            pointer,
        } => {
            configure_kvm(inner, enabled, place, unplace, clipboard, pointer)?;
            ResponseData::Kvm(inner.kvm_info())
        }
        Request::Ping { device_id } => {
            let id = parse_id(&device_id)?;
            ResponseData::Pong {
                rtt_ms: ping(inner, id).await?,
            }
        }
        Request::Send { device_id, paths } => {
            let id = parse_id(&device_id)?;
            ResponseData::TransferStarted {
                transfer_id: crate::transfers::start_send(inner, id, paths).await?,
            }
        }
        Request::ListTransfers { limit } => {
            let transfers = inner
                .transfers
                .list(limit.clamp(1, 1000))?
                .into_iter()
                .map(|r| {
                    let t = inner.progress.get(&r.id);
                    crate::progress::to_info(r, t.as_deref())
                })
                .collect();
            ResponseData::Transfers { transfers }
        }
        Request::TransferDecision {
            transfer_id,
            accept,
        } => {
            if !inner.transfer_state.decide(&transfer_id, accept) {
                return Err(AgentError::Invalid("no such pending transfer".into()));
            }
            ResponseData::Done
        }
        Request::PauseTransfer { transfer_id } => {
            crate::transfers::pause(inner, &transfer_id)?;
            ResponseData::Done
        }
        Request::ResumeTransfer { transfer_id } => {
            crate::transfers::resume(inner, &transfer_id)?;
            ResponseData::Done
        }
        Request::CancelTransfer { transfer_id } => {
            crate::transfers::cancel(inner, &transfer_id)?;
            ResponseData::Done
        }
        Request::ListPrompts => ResponseData::Prompts {
            pairs: inner.pairing.prompts(),
            transfers: inner.transfer_state.prompts(),
        },
        Request::Audit { limit } => ResponseData::Audit {
            events: inner
                .trust
                .recent_audit(limit.clamp(1, 1000))?
                .into_iter()
                .map(|a| AuditEntry {
                    ts: a.ts,
                    device: a.device,
                    event: a.event,
                    detail: a.detail,
                })
                .collect(),
        },
        Request::UpdateSettings { settings } => {
            update_settings(inner, settings)?;
            ResponseData::Status(status(inner))
        }
        Request::Subscribe => ResponseData::Done,
        Request::Shutdown => {
            inner.shutdown.notify_waiters();
            ResponseData::Done
        }
    })
}

fn status(inner: &Inner) -> StatusInfo {
    let cfg = inner.cfg();
    StatusInfo {
        api_version: API_VERSION,
        version: noosync_core::VERSION.to_string(),
        device_id: inner.device_id.to_string(),
        device_name: cfg.device_name.clone(),
        platform: noosync_protocol::current_platform().to_string(),
        port: inner.endpoint.local_addr().map(|a| a.port()).unwrap_or(0),
        download_dir: cfg.download_dir(&inner.paths),
        discovery_enabled: cfg.discovery_enabled,
        uptime_secs: inner.started.elapsed().as_secs(),
        active_connections: inner
            .connections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len(),
        max_bytes_per_sec: cfg.transfer.max_bytes_per_sec,
        max_file_size: cfg.transfer.max_file_size,
        max_transfer_size: cfg.transfer.max_transfer_size,
        blocked_extensions: cfg.transfer.blocked_extensions.clone(),
        policy: inner.policy.as_ref().map(|p| noosync_ipc::api::PolicyInfo {
            path: p.path.clone(),
            organization: p.policy.organization.clone(),
            rules: p.policy.summary(),
            deny_capabilities: p.policy.deny_capabilities.clone(),
            require_transfer_approval: p.policy.require_transfer_approval,
            forbid_own_device: p.policy.forbid_own_device,
            download_dir_locked: p.policy.download_dir.is_some(),
            kvm_locked: p.policy.disable_kvm,
            remote_ask_locked: p.policy.require_remote_approval,
        }),
    }
}

fn devices(inner: &Inner) -> Result<Vec<DeviceEntry>, AgentError> {
    let mut out: BTreeMap<DeviceId, DeviceEntry> = BTreeMap::new();
    for d in inner.trust.list()? {
        out.insert(
            d.id,
            DeviceEntry {
                device_id: d.id.to_string(),
                name: d.name,
                trusted: true,
                discovered: false,
                connected: false,
                addresses: d.last_addr.into_iter().collect(),
                platform: String::new(),
                version: String::new(),
                capabilities: d
                    .capabilities
                    .iter()
                    .map(|c| c.name().to_string())
                    .collect(),
                auto_accept: d.auto_accept,
                own_device: inner.trust.is_own(d.id).unwrap_or(false),
                last_seen: d.last_seen,
                rtt_ms: None,
                reported_name: d.alias.is_some().then(|| d.reported_name.clone()),
                alias: d.alias,
            },
        );
    }
    for (id, ann) in inner
        .discovered
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
    {
        let addrs: Vec<String> = ann
            .addresses
            .iter()
            .map(|ip| std::net::SocketAddr::new(*ip, ann.port).to_string())
            .collect();
        let e = out.entry(*id).or_insert_with(|| DeviceEntry {
            device_id: id.to_string(),
            name: crate::util::clean_name(&ann.name),
            trusted: false,
            discovered: true,
            connected: false,
            addresses: Vec::new(),
            platform: String::new(),
            version: String::new(),
            capabilities: Vec::new(),
            auto_accept: false,
            own_device: false,
            last_seen: None,
            rtt_ms: None,
            alias: None,
            reported_name: None,
        });
        e.discovered = true;
        e.addresses = addrs;
        e.platform = crate::util::clean_name(&ann.platform);
        e.version = crate::util::clean_name(&ann.version);
    }
    for (id, conn) in inner
        .connections
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
    {
        if conn.is_closed() {
            continue;
        }
        if let Some(e) = out.get_mut(id) {
            e.connected = true;
            e.rtt_ms = Some(conn.rtt().as_secs_f64() * 1000.0);
            if !e.discovered {
                e.addresses = vec![conn.remote_addr().to_string()];
            }
        }
    }
    Ok(out.into_values().collect())
}

async fn ping(inner: &Arc<Inner>, id: DeviceId) -> Result<f64, AgentError> {
    if !inner.trust.is_trusted(id)? {
        return Err(AgentError::NotPaired(id.short()));
    }
    let conn = crate::connections::connect_to(inner, id).await?;
    let start = Instant::now();
    let (mut send, mut recv) = conn.open_bi().await?;
    let nonce = u64::from_le_bytes(noosync_core::util::random_bytes::<8>()?);
    write_envelope(
        &mut send,
        &pb::Envelope::new(Body::Ping(pb::Ping { nonce })),
    )
    .await?;
    let _ = send.finish();
    let env = tokio::time::timeout(Duration::from_secs(10), read_envelope(&mut recv))
        .await
        .map_err(|_| AgentError::Timeout("ping"))??;
    match env.body {
        Some(Body::Pong(p)) if p.nonce == nonce => Ok(start.elapsed().as_secs_f64() * 1000.0),
        Some(Body::Error(e)) => Err(AgentError::Peer {
            code: pb::ErrorCode::try_from(e.code).unwrap_or(pb::ErrorCode::Unspecified),
            message: e.message,
        }),
        _ => Err(AgentError::Invalid("bad ping reply".into())),
    }
}

fn configure_kvm(
    inner: &Arc<Inner>,
    enabled: Option<bool>,
    place: Option<noosync_ipc::KvmPlacement>,
    unplace: Option<String>,
    clipboard: Option<bool>,
    pointer: Option<noosync_ipc::PointerSettings>,
) -> Result<(), AgentError> {
    if let Some(p) = &place {
        let id = parse_id(&p.device_id)?;
        if !inner.trust.is_trusted(id)? {
            return Err(AgentError::NotPaired(id.short()));
        }
        p.edge
            .parse::<noosync_input::Edge>()
            .map_err(AgentError::Invalid)?;
    }
    let unplace = unplace.map(|d| parse_id(&d)).transpose()?;
    let pol = inner.trust.policy();
    if enabled == Some(true) && pol.disable_kvm {
        return Err(policy_locked(inner, "keyboard and mouse sharing is off"));
    }
    if clipboard == Some(true) && pol.denies("CLIPBOARD") {
        return Err(policy_locked(inner, "clipboard sync is off"));
    }
    {
        let mut cfg = inner.config.write().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = enabled {
            cfg.kvm.enabled = e;
        }
        if let Some(c) = clipboard {
            cfg.kvm.clipboard = c;
        }
        if let Some(id) = unplace {
            cfg.kvm.neighbors.retain(|n| n.device_id != id.to_string());
        }
        if let Some(p) = place {
            let id = parse_id(&p.device_id)?;
            cfg.kvm.neighbors.retain(|n| n.device_id != id.to_string());
            cfg.kvm.neighbors.push(noosync_core::KvmNeighbor {
                device_id: id.to_string(),
                edge: p.edge,
                start: p.start.unwrap_or(0.0),
                end: p.end.unwrap_or(1.0),
            });
        }
        if let Some(pt) = pointer {
            if let Some(v) = pt.speed {
                cfg.kvm.pointer_speed = v;
            }
            if let Some(v) = pt.scroll_speed {
                cfg.kvm.scroll_speed = v;
            }
            if let Some(v) = pt.invert_scroll {
                cfg.kvm.invert_scroll = v;
            }
        }
        cfg.kvm = std::mem::take(&mut cfg.kvm).sanitized();
        cfg.save(&inner.paths.config_file())?;
    }
    crate::kvm::reconfigure(inner);
    Ok(())
}

/// Error for a setting the organisation policy does not let the user change.
fn policy_locked(inner: &Inner, what: &str) -> AgentError {
    let org = &inner.trust.policy().organization;
    let by = if org.is_empty() {
        "this computer's policy".to_string()
    } else {
        format!("the policy set by {org}")
    };
    AgentError::Invalid(format!("locked by {by}: {what}"))
}

fn update_settings(inner: &Arc<Inner>, s: SettingsUpdate) -> Result<(), AgentError> {
    let renamed;
    {
        let mut cfg = inner.config.write().unwrap_or_else(|e| e.into_inner());
        renamed = s
            .device_name
            .as_ref()
            .is_some_and(|n| *n != cfg.device_name);
        if let Some(n) = s.device_name {
            let n = crate::util::clean_name(&n);
            cfg.device_name = n;
        }
        if let Some(d) = s.download_dir {
            if inner.trust.policy().download_dir.is_some() {
                return Err(policy_locked(inner, "the download folder is fixed"));
            }
            if !d.is_absolute() {
                return Err(AgentError::Invalid(
                    "download directory must be absolute".into(),
                ));
            }
            cfg.download_dir = Some(d);
        }
        if let Some(r) = s.max_bytes_per_sec {
            cfg.transfer.max_bytes_per_sec = r;
        }
        if let Some(v) = s.max_file_size {
            cfg.transfer.max_file_size = v;
        }
        if let Some(v) = s.max_transfer_size {
            cfg.transfer.max_transfer_size = v;
        }
        if let Some(v) = s.blocked_extensions {
            cfg.transfer.blocked_extensions = v;
        }
        cfg.transfer = std::mem::take(&mut cfg.transfer).sanitized();
        cfg.save(&inner.paths.config_file())?;
    }
    if renamed && inner.cfg().discovery_enabled {
        inner.start_discovery()?;
    }
    Ok(())
}

/// Apply what follows from a device's new capabilities to running sessions.
fn capabilities_changed(inner: &Arc<Inner>, id: DeviceId, caps: CapabilitySet) {
    if !caps.contains(Capability::Input) {
        inner.kvm.drop_controller(id);
    }
    if !caps.contains(Capability::Audio) {
        inner.audio.permission_removed(id);
    }
    if caps.contains(Capability::Clipboard) {
        crate::kvm::clipboard_granted(inner, id);
    }
    inner.remote.permissions_changed(
        id,
        caps.contains(Capability::Screen),
        caps.contains(Capability::Remote),
    );
}
