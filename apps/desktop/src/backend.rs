//! Background worker: owns the IPC client and mirrors agent state.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use noosync_core::Paths;
use noosync_ipc::{
    Client, DeviceEntry, Event, KvmInfo, KvmPlacement, PairPrompt, PeerTarget, Request,
    ResponseData, SettingsUpdate, StatusInfo, TransferInfo, TransferPrompt,
};
use tokio::sync::mpsc;

/// Everything the UI renders. Updated only from agent responses/events.
#[derive(Default)]
pub struct State {
    pub connected: bool,
    pub connection_error: Option<String>,
    pub status: Option<StatusInfo>,
    pub devices: Vec<DeviceEntry>,
    pub transfers: Vec<TransferInfo>,
    pub pair_prompts: Vec<PairPrompt>,
    pub transfer_prompts: Vec<TransferPrompt>,
    pub audit: Vec<noosync_ipc::AuditEntry>,
    pub kvm: Option<KvmInfo>,
    pub remote: Option<noosync_ipc::RemoteInfo>,
    pub notices: Vec<Notice>,
    /// Links other devices offered; shown until opened or dismissed.
    pub links: Vec<noosync_ipc::LinkInfo>,
    pub audio: Option<noosync_ipc::AudioInfo>,
    pub busy: bool,
}

#[derive(Clone)]
pub struct Notice {
    pub text: String,
    pub error: bool,
    pub at: std::time::Instant,
}

#[derive(Debug)]
pub enum Command {
    StartAgent,
    Pair(PeerTarget),
    PairDecision {
        pair_id: String,
        accept: bool,
    },
    TransferDecision {
        transfer_id: String,
        accept: bool,
    },
    Send {
        device_id: String,
        paths: Vec<PathBuf>,
    },
    PickAndSend {
        device_id: String,
        folder: bool,
    },
    Pause(String),
    Resume(String),
    Cancel(String),
    Revoke(String),
    AutoAccept {
        device_id: String,
        enabled: bool,
    },
    OwnDevice {
        device_id: String,
        enabled: bool,
    },
    SetAlias {
        device_id: String,
        alias: Option<String>,
    },
    Ping(String),
    /// Turn one permission of a paired device on or off.
    SetCapability {
        device_id: String,
        capability: String,
        on: bool,
    },
    Kvm {
        enabled: Option<bool>,
        place: Option<KvmPlacement>,
        unplace: Option<String>,
        clipboard: Option<bool>,
        pointer: Option<noosync_ipc::PointerSettings>,
    },
    RemoteDecision {
        request_id: String,
        accept: bool,
    },
    SendLink {
        device_id: String,
        url: String,
    },
    DismissLink {
        id: String,
    },
    AudioListen {
        device_id: String,
        on: bool,
    },
    RemoteDisconnect(String),
    RemoteResetScreens,
    SendCopiedLink {
        device_id: String,
    },
    SendText {
        device_id: String,
        text: String,
    },
    RemoteConfigure {
        ask: Option<bool>,
        max_fps: Option<u32>,
        bitrate_kbps: Option<u32>,
    },
    Settings(SettingsUpdate),
    PickDownloadDir,
    LoadAudit,
}

#[derive(Clone)]
pub struct Backend {
    pub state: Arc<Mutex<State>>,
    pub paths: Paths,
    tx: mpsc::Sender<Command>,
}

impl Backend {
    pub fn start(ctx: egui::Context, paths: Paths) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        // Bounded: commands come from clicks; if the worker is stalled, extra
        // clicks are dropped rather than queued without limit.
        let (tx, rx) = mpsc::channel(64);
        let st = state.clone();
        let agent_paths = paths.clone();
        let spawned = std::thread::Builder::new()
            .name("noosync-ui-backend".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        lock(&st).connection_error = Some(format!("runtime error: {e}"));
                        return;
                    }
                };
                rt.block_on(worker(ctx, paths, st, rx));
            });
        if let Err(e) = spawned {
            lock(&state).connection_error = Some(format!("cannot start worker: {e}"));
        }
        Self {
            state,
            paths: agent_paths,
            tx,
        }
    }

    pub fn send(&self, cmd: Command) {
        if self.tx.try_send(cmd).is_err() {
            notice(&self.state, "Busy, please try again.", true);
        }
    }
}

pub fn lock(s: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

fn notice(state: &Mutex<State>, text: impl Into<String>, error: bool) {
    let mut s = lock(state);
    s.notices.push(Notice {
        text: text.into(),
        error,
        at: std::time::Instant::now(),
    });
    if s.notices.len() > 5 {
        s.notices.remove(0);
    }
}

async fn worker(
    ctx: egui::Context,
    paths: Paths,
    state: Arc<Mutex<State>>,
    mut rx: mpsc::Receiver<Command>,
) {
    loop {
        match Client::connect(&paths).await {
            Ok(client) => {
                {
                    let mut s = lock(&state);
                    s.connected = true;
                    s.connection_error = None;
                }
                let client = Arc::new(client);
                if let Err(e) = session(&ctx, &client, &state, &mut rx).await {
                    tracing::info!("agent session ended: {e}");
                }
                let mut s = lock(&state);
                s.connected = false;
                s.connection_error = Some("connection to the agent was lost".into());
            }
            Err(e) => {
                lock(&state).connection_error = Some(e.to_string());
                ctx.request_repaint();
                // While disconnected, still honour "start agent".
                let wait = tokio::time::sleep(Duration::from_secs(2));
                tokio::pin!(wait);
                loop {
                    tokio::select! {
                        () = &mut wait => break,
                        cmd = rx.recv() => match cmd {
                            Some(Command::StartAgent) => start_agent(&state),
                            Some(_) => notice(&state, "The agent is not running.", true),
                            None => return,
                        }
                    }
                }
            }
        }
        ctx.request_repaint();
    }
}

/// Launch `noosyncd` from the same directory as this executable. The child
/// inherits `NOOSYNC_HOME`, so it serves the same state this window reads.
fn start_agent(state: &Mutex<State>) {
    let exe = std::env::current_exe().ok().and_then(|p| {
        p.parent().map(|d| {
            d.join(if cfg!(windows) {
                "noosyncd.exe"
            } else {
                "noosyncd"
            })
        })
    });
    let Some(exe) = exe.filter(|p| p.exists()) else {
        notice(
            state,
            "noosyncd was not found next to this application.",
            true,
        );
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(_) => notice(state, "Starting the Noosync agent…", false),
        Err(e) => notice(state, format!("Could not start the agent: {e}"), true),
    }
}

async fn refresh_all(client: &Client, state: &Mutex<State>) -> Result<(), noosync_ipc::IpcError> {
    let status = client.call(Request::Status).await?;
    let devices = client.call(Request::ListDevices).await?;
    let transfers = client.call(Request::ListTransfers { limit: 200 }).await?;
    let prompts = client.call(Request::ListPrompts).await?;
    let kvm = client.call(Request::KvmStatus).await?;
    let remote = client.call(Request::RemoteStatus).await?;
    let links = client.call(Request::Links).await?;
    let audio = client.call(Request::AudioStatus).await?;
    let mut s = lock(state);
    if let ResponseData::Audio(a) = audio {
        s.audio = Some(a);
    }
    if let ResponseData::Links { links: l } = links {
        s.links = l;
    }
    if let ResponseData::Remote(r) = remote {
        s.remote = Some(r);
    }
    if let ResponseData::Kvm(k) = kvm {
        s.kvm = Some(k);
    }
    if let ResponseData::Status(st) = status {
        s.status = Some(st);
    }
    if let ResponseData::Devices { devices } = devices {
        s.devices = devices;
    }
    if let ResponseData::Transfers { transfers } = transfers {
        s.transfers = transfers;
    }
    if let ResponseData::Prompts { pairs, transfers } = prompts {
        s.pair_prompts = pairs;
        s.transfer_prompts = transfers;
    }
    Ok(())
}

async fn refresh_devices(
    client: &Client,
    state: &Mutex<State>,
) -> Result<(), noosync_ipc::IpcError> {
    if let ResponseData::Devices { devices } = client.call(Request::ListDevices).await? {
        lock(state).devices = devices;
    }
    Ok(())
}

async fn session(
    ctx: &egui::Context,
    client: &Arc<Client>,
    state: &Arc<Mutex<State>>,
    rx: &mut mpsc::Receiver<Command>,
) -> Result<(), noosync_ipc::IpcError> {
    let mut events = client.subscribe().await?;
    refresh_all(client, state).await?;
    ctx.request_repaint();
    let mut periodic = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            ev = events.recv() => {
                let Some(ev) = ev else { return Err(noosync_ipc::IpcError::Closed) };
                handle_event(client, state, ev).await?;
            }
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                // Commands run concurrently so a slow one (e.g. a file
                // dialog) never blocks event processing.
                let client = client.clone();
                let state = state.clone();
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    if let Err(e) = run_command(&client, &state, cmd).await {
                        notice(&state, e.to_string(), true);
                    }
                    ctx.request_repaint();
                });
            }
            _ = periodic.tick() => {
                // RTT and status refresh at a low rate.
                if let ResponseData::Status(st) = client.call(Request::Status).await? {
                    lock(state).status = Some(st);
                }
                refresh_devices(client, state).await?;
            }
        }
        ctx.request_repaint();
    }
}

async fn handle_event(
    client: &Client,
    state: &Mutex<State>,
    ev: Event,
) -> Result<(), noosync_ipc::IpcError> {
    match ev {
        Event::DevicesChanged => refresh_devices(client, state).await?,
        Event::AudioChanged(a) => lock(state).audio = Some(a),
        Event::LinkReceived(l) => {
            let mut s = lock(state);
            s.links.retain(|x| x.id != l.id);
            s.links.insert(0, l);
            s.links.truncate(20);
        }
        Event::PairRequested(p) => {
            let mut s = lock(state);
            s.pair_prompts.retain(|x| x.pair_id != p.pair_id);
            s.pair_prompts.push(p);
        }
        Event::PairFinished {
            pair_id,
            success,
            message,
            ..
        } => {
            lock(state).pair_prompts.retain(|x| x.pair_id != pair_id);
            notice(state, message, !success);
            refresh_devices(client, state).await?;
        }
        Event::TransferRequested(t) => {
            let mut s = lock(state);
            s.transfer_prompts
                .retain(|x| x.transfer_id != t.transfer_id);
            s.transfer_prompts.push(t);
        }
        Event::TransferUpdated(t) => {
            let mut s = lock(state);
            if t.status != "awaiting_consent" {
                s.transfer_prompts.retain(|x| x.transfer_id != t.id);
            }
            if let Some(slot) = s.transfers.iter_mut().find(|x| x.id == t.id) {
                *slot = t;
            } else {
                s.transfers.insert(0, t);
            }
        }
        Event::KvmChanged(k) => lock(state).kvm = Some(k),
        Event::RemoteChanged(r) => lock(state).remote = Some(r),
        Event::RemoteRequested(_) => {
            if let ResponseData::Remote(r) = client.call(Request::RemoteStatus).await? {
                lock(state).remote = Some(r);
            }
        }
        Event::Lagged => refresh_all(client, state).await?,
    }
    Ok(())
}

async fn run_command(
    client: &Client,
    state: &Mutex<State>,
    cmd: Command,
) -> Result<(), noosync_ipc::IpcError> {
    match cmd {
        Command::StartAgent => notice(state, "The agent is already running.", false),
        Command::Pair(target) => {
            lock(state).busy = true;
            let r = client.call(Request::Pair { target }).await;
            lock(state).busy = false;
            if let ResponseData::PairStarted(p) = r? {
                let mut s = lock(state);
                s.pair_prompts.retain(|x| x.pair_id != p.pair_id);
                s.pair_prompts.push(p);
            }
        }
        Command::PairDecision { pair_id, accept } => {
            lock(state).pair_prompts.retain(|x| x.pair_id != pair_id);
            client
                .call(Request::PairDecision { pair_id, accept })
                .await?;
        }
        Command::TransferDecision {
            transfer_id,
            accept,
        } => {
            lock(state)
                .transfer_prompts
                .retain(|x| x.transfer_id != transfer_id);
            client
                .call(Request::TransferDecision {
                    transfer_id,
                    accept,
                })
                .await?;
        }
        Command::Send { device_id, paths } => {
            client.call(Request::Send { device_id, paths }).await?;
        }
        Command::PickAndSend { device_id, folder } => {
            let dialog = rfd::AsyncFileDialog::new().set_title("Send with Noosync");
            let picked: Vec<PathBuf> = if folder {
                dialog
                    .pick_folder()
                    .await
                    .map(|f| vec![f.path().to_path_buf()])
                    .unwrap_or_default()
            } else {
                dialog
                    .pick_files()
                    .await
                    .map(|v| v.iter().map(|f| f.path().to_path_buf()).collect())
                    .unwrap_or_default()
            };
            if !picked.is_empty() {
                client
                    .call(Request::Send {
                        device_id,
                        paths: picked,
                    })
                    .await?;
            }
        }
        Command::Pause(id) => {
            client
                .call(Request::PauseTransfer { transfer_id: id })
                .await?;
        }
        Command::Resume(id) => {
            client
                .call(Request::ResumeTransfer { transfer_id: id })
                .await?;
        }
        Command::Cancel(id) => {
            client
                .call(Request::CancelTransfer { transfer_id: id })
                .await?;
        }
        Command::SendLink { device_id, url } => {
            client
                .call(Request::SendLink {
                    device_id,
                    url,
                    title: None,
                })
                .await?;
            lock(state).notices.push(Notice {
                text: "Link sent.".into(),
                error: false,
                at: std::time::Instant::now(),
            });
        }
        Command::AudioListen { device_id, on } => {
            if let ResponseData::Audio(a) =
                client.call(Request::AudioListen { device_id, on }).await?
            {
                lock(state).audio = Some(a);
            }
        }
        Command::DismissLink { id } => {
            lock(state).links.retain(|l| l.id != id);
            client.call(Request::DismissLink { id }).await?;
        }
        Command::RemoteDecision { request_id, accept } => {
            if let Some(r) = lock(state).remote.as_mut() {
                r.pending.retain(|p| p.request_id != request_id);
            }
            client
                .call(Request::RemoteDecision { request_id, accept })
                .await?;
        }
        Command::RemoteDisconnect(device_id) => {
            client.call(Request::RemoteDisconnect { device_id }).await?;
        }
        Command::SendText { device_id, text } => {
            client.call(Request::SendText { device_id, text }).await?;
            notice(state, "Text sent to the other device's clipboard.", false);
        }
        Command::SendCopiedLink { device_id } => {
            client.call(Request::SendCopiedLink { device_id }).await?;
            notice(state, "Link sent: it opens on the other device.", false);
        }
        Command::RemoteResetScreens => {
            client.call(Request::RemoteResetScreens).await?;
            notice(
                state,
                "The next screen session asks which screens to share.",
                false,
            );
        }
        Command::RemoteConfigure {
            ask,
            max_fps,
            bitrate_kbps,
        } => {
            if let ResponseData::Remote(r) = client
                .call(Request::RemoteConfigure {
                    ask,
                    max_fps,
                    bitrate_kbps,
                })
                .await?
            {
                lock(state).remote = Some(r);
            }
        }
        Command::Revoke(id) => {
            client.call(Request::Revoke { device_id: id }).await?;
            notice(state, "Device trust revoked.", false);
        }
        Command::OwnDevice { device_id, enabled } => {
            client
                .call(Request::SetOwnDevice { device_id, enabled })
                .await?;
        }
        Command::AutoAccept { device_id, enabled } => {
            client
                .call(Request::SetAutoAccept { device_id, enabled })
                .await?;
        }
        Command::SetAlias { device_id, alias } => {
            client.call(Request::SetAlias { device_id, alias }).await?;
        }
        Command::Ping(device_id) => {
            if let ResponseData::Pong { rtt_ms } = client.call(Request::Ping { device_id }).await? {
                notice(state, format!("Round-trip time: {rtt_ms:.2} ms"), false);
            }
        }
        Command::SetCapability {
            device_id,
            capability,
            on,
        } => {
            let mut caps = lock(state)
                .devices
                .iter()
                .find(|d| d.device_id == device_id)
                .map(|d| d.capabilities.clone())
                .unwrap_or_default();
            caps.retain(|c| !c.eq_ignore_ascii_case(&capability));
            if on {
                caps.push(capability.to_ascii_uppercase());
            }
            client
                .call(Request::SetCapabilities {
                    device_id,
                    capabilities: caps,
                })
                .await?;
        }
        Command::Kvm {
            enabled,
            place,
            unplace,
            clipboard,
            pointer,
        } => {
            if let ResponseData::Kvm(k) = client
                .call(Request::KvmConfigure {
                    enabled,
                    place,
                    unplace,
                    clipboard,
                    pointer,
                })
                .await?
            {
                lock(state).kvm = Some(k);
            }
        }
        Command::Settings(settings) => {
            if let ResponseData::Status(st) =
                client.call(Request::UpdateSettings { settings }).await?
            {
                lock(state).status = Some(st);
            }
            notice(state, "Settings saved.", false);
        }
        Command::PickDownloadDir => {
            if let Some(dir) = rfd::AsyncFileDialog::new()
                .set_title("Choose download folder")
                .pick_folder()
                .await
            {
                let settings = SettingsUpdate {
                    download_dir: Some(dir.path().to_path_buf()),
                    ..Default::default()
                };
                if let ResponseData::Status(st) =
                    client.call(Request::UpdateSettings { settings }).await?
                {
                    lock(state).status = Some(st);
                }
            }
        }
        Command::LoadAudit => {
            if let ResponseData::Audit { events } =
                client.call(Request::Audit { limit: 100 }).await?
            {
                lock(state).audit = events;
            }
        }
    }
    Ok(())
}
