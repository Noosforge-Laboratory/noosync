//! Linux backend for GNOME (and other desktops with the same portals):
//!
//! * displays: `org.gnome.Mutter.DisplayConfig.GetCurrentState` (logical
//!   layout, the coordinate space of the InputCapture zones);
//! * capture: InputCapture portal + libei receiver (`reis`);
//! * injection and clipboard: one RemoteDesktop portal session shared by
//!   both (a single permission dialog), with a restore token so the user
//!   approves once.
//!
//! Every facility runs on its own thread with a single-threaded runtime
//! (portal and libei objects are not `Send`).
//!
//! Phase 0 lessons applied: the EI seat is bound as soon as it is announced;
//! every clipboard transfer request is answered; clipboard text is
//! requested as `text/plain;charset=utf-8` regardless of the advertised list.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ashpd::desktop::PersistMode;
use ashpd::desktop::clipboard::{Clipboard, SetSelectionOptions};
use ashpd::desktop::input_capture::{
    ActivatedBarrier, Barrier, BarrierID, BarrierPosition, Capabilities, CreateSessionOptions,
    InputCapture, ReleaseOptions,
};
use ashpd::desktop::remote_desktop::{
    Axis, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions,
};
use futures_util::StreamExt;
use reis::ei;
use reis::event::{DeviceCapability, EiEvent};
use tokio::sync::mpsc;
use zbus::zvariant::OwnedValue;

use crate::backend::*;
use crate::event::InputEvent;
use crate::keymap;
use crate::layout::{Desktop, Edge, Rect};

const TEXT_MIME: &str = "text/plain;charset=utf-8";
const PNG_MIME: &str = "image/png";
/// What Nautilus (and other GNOME apps) put on the clipboard for copied files.
const GNOME_FILES_MIME: &str = "x-special/gnome-copied-files";
const URI_LIST_MIME: &str = "text/uri-list";

/// MIME types offered for a clipboard content.
fn offer_mimes(cmd: &ClipboardCmd) -> &'static [&'static str] {
    match cmd {
        ClipboardCmd::SetText(_) => &[TEXT_MIME, "text/plain", "UTF8_STRING"],
        ClipboardCmd::SetImage { text: None, .. } => &[PNG_MIME],
        ClipboardCmd::SetImage { text: Some(_), .. } => {
            &[PNG_MIME, TEXT_MIME, "text/plain", "UTF8_STRING"]
        }
        ClipboardCmd::SetFiles(_) => &[GNOME_FILES_MIME, URI_LIST_MIME, TEXT_MIME, "text/plain"],
    }
}

/// The bytes of a clipboard content in the requested MIME type.
fn offer_bytes(cmd: &ClipboardCmd, mime: &str) -> Vec<u8> {
    match cmd {
        ClipboardCmd::SetText(t) => t.as_bytes().to_vec(),
        ClipboardCmd::SetImage { png, text } => {
            if mime == PNG_MIME {
                png.clone()
            } else {
                text.clone().unwrap_or_default().into_bytes()
            }
        }
        ClipboardCmd::SetFiles(files) => {
            let uris: Vec<String> = files.iter().map(|p| file_uri(p)).collect();
            match mime {
                GNOME_FILES_MIME => format!("copy\n{}", uris.join("\n")).into_bytes(),
                URI_LIST_MIME => format!("{}\r\n", uris.join("\r\n")).into_bytes(),
                // Plain text: the paths, one per line.
                _ => files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into_bytes(),
            }
        }
    }
}

/// `file://` URI of an absolute path, percent-encoding what URIs require.
fn file_uri(p: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Local files from a uri-list or gnome-copied-files text (`file://` only;
/// other schemes and relative paths are ignored).
fn parse_file_uris(text: &str) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    text.lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix("file://"))
        .filter_map(|rest| {
            // Optional host part: "file://localhost/..." or "file:///...".
            let path = rest.strip_prefix("localhost").unwrap_or(rest);
            if !path.starts_with('/') {
                return None;
            }
            let bytes = path.as_bytes();
            let mut out = Vec::with_capacity(bytes.len());
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'%'
                    && let Some(h) = bytes.get(i + 1..i + 3)
                    && let Ok(v) = u8::from_str_radix(std::str::from_utf8(h).ok()?, 16)
                {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            if out.contains(&0) {
                return None;
            }
            Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
        })
        .filter(|p| {
            p.is_absolute()
                && !p
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
        })
        .collect()
}
const MAX_CLIPBOARD: usize = 16 * 1024 * 1024;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct LinuxPlatform {
    state_dir: PathBuf,
    session: Mutex<Option<mpsc::Sender<ActorMsg>>>,
}

impl LinuxPlatform {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            session: Mutex::new(None),
        }
    }

    fn token_file(&self) -> PathBuf {
        self.state_dir.join("remote-desktop.token")
    }

    /// The shared RemoteDesktop session actor, started on first use.
    fn actor(&self) -> Result<mpsc::Sender<ActorMsg>, InputError> {
        let mut g = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = g.as_ref().filter(|t| !t.is_closed()) {
            return Ok(tx.clone());
        }
        let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
        let token_file = self.token_file();
        run_thread("noosync-remote-desktop", move || {
            session_actor(rx, token_file)
        })?;
        *g = Some(tx.clone());
        Ok(tx)
    }
}

fn run_thread<F, Fut>(name: &str, f: F) -> Result<(), InputError>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(f()),
                Err(e) => tracing::error!("input runtime: {e}"),
            }
        })
        .map(|_| ())
        .map_err(|e| InputError::Backend(e.to_string()))
}

impl Platform for LinuxPlatform {
    fn name(&self) -> &'static str {
        "linux-portal"
    }

    fn displays(&self) -> Result<Desktop, InputError> {
        let (tx, rx) = std::sync::mpsc::channel();
        run_thread("noosync-displays", move || async move {
            let _ = tx.send(mutter_displays().await.map_err(|e| e.to_string()));
        })?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| InputError::Backend("display query timed out".into()))?
            .map_err(|e| InputError::Unsupported(format!("monitor layout unavailable ({e})")))
    }

    fn start_capture(&self) -> Result<CaptureHandle, InputError> {
        let (cmd, crx) = mpsc::channel(CHANNEL_CAPACITY);
        let (etx, events) = mpsc::channel(CHANNEL_CAPACITY);
        run_thread("noosync-capture", move || async move {
            let fail = etx.clone();
            if let Err(e) = capture_main(crx, etx).await {
                tracing::warn!("input capture: {e}");
                let _ = fail.send(CaptureEvent::Failed(e.to_string())).await;
            }
        })?;
        Ok(CaptureHandle { cmd, events })
    }

    fn start_inject(&self) -> Result<InjectHandle, InputError> {
        let (cmd, crx) = mpsc::channel(CHANNEL_CAPACITY);
        let (etx, events) = mpsc::channel(CHANNEL_CAPACITY);
        self.actor()?
            .try_send(ActorMsg::AttachInject(crx, etx))
            .map_err(|_| InputError::Stopped)?;
        Ok(InjectHandle { cmd, events })
    }

    fn start_clipboard(&self) -> Result<ClipboardHandle, InputError> {
        let (cmd, crx) = mpsc::channel(CHANNEL_CAPACITY);
        let (etx, events) = mpsc::channel(CHANNEL_CAPACITY);
        self.actor()?
            .try_send(ActorMsg::AttachClipboard(crx, etx))
            .map_err(|_| InputError::Stopped)?;
        Ok(ClipboardHandle { cmd, events })
    }
}

// ================================================================ displays

type MonitorSpec = (String, String, String, String);
type Mode = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, OwnedValue>,
);
type Monitor = (MonitorSpec, Vec<Mode>, HashMap<String, OwnedValue>);
type Logical = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<MonitorSpec>,
    HashMap<String, OwnedValue>,
);

async fn mutter_displays() -> Result<Desktop, BoxError> {
    let conn = zbus::Connection::session().await?;
    let reply = conn
        .call_method(
            Some("org.gnome.Mutter.DisplayConfig"),
            "/org/gnome/Mutter/DisplayConfig",
            Some("org.gnome.Mutter.DisplayConfig"),
            "GetCurrentState",
            &(),
        )
        .await?;
    let (_serial, monitors, logical, props): (
        u32,
        Vec<Monitor>,
        Vec<Logical>,
        HashMap<String, OwnedValue>,
    ) = reply.body().deserialize()?;
    // 1 = logical pixels (sizes are mode size / scale), 2 = physical.
    let logical_layout = props
        .get("layout-mode")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1)
        == 1;
    let mut rects = Vec::new();
    for (x, y, scale, transform, _primary, specs, _) in &logical {
        let Some(spec) = specs.first() else { continue };
        let Some((_, modes, _)) = monitors.iter().find(|m| m.0 == *spec) else {
            continue;
        };
        let Some(mode) = modes.iter().find(|m| {
            m.6.get("is-current")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false)
        }) else {
            continue;
        };
        let (mut w, mut h) = (mode.1, mode.2);
        if transform % 2 == 1 {
            std::mem::swap(&mut w, &mut h); // rotated 90/270
        }
        if logical_layout && *scale > 0.0 {
            w = (f64::from(w) / scale).round() as i32;
            h = (f64::from(h) / scale).round() as i32;
        }
        rects.push(Rect::new(*x, *y, w, h));
    }
    if rects.is_empty() {
        return Err("no active monitors".into());
    }
    Ok(Desktop::new(rects))
}

// ================================================================= capture

async fn capture_main(
    mut cmds: mpsc::Receiver<CaptureCmd>,
    events: mpsc::Sender<CaptureEvent>,
) -> Result<(), BoxError> {
    let ic = InputCapture::new().await?;
    let _ = events.send(CaptureEvent::PermissionPending).await;
    let (session, caps) = ic
        .create_session(
            None,
            CreateSessionOptions::default()
                .set_capabilities(Capabilities::KEYBOARD | Capabilities::POINTER),
        )
        .await?;
    if !caps.contains(Capabilities::POINTER) {
        return Err("pointer capture was not granted".into());
    }
    let fd = ic.connect_to_eis(&session, Default::default()).await?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    let context = ei::Context::new(stream)?;
    context.flush()?;
    let (_conn, mut ei_events) = context
        .handshake_tokio("noosync", ei::handshake::ContextType::Receiver)
        .await?;
    let mut activated = Box::pin(ic.receive_activated().await?);
    let mut deactivated = Box::pin(ic.receive_deactivated().await?);

    let mut barriers: HashMap<u32, Edge> = HashMap::new();
    let mut zones_desktop = Desktop::default();
    let mut activation: Option<u32> = None;
    let mut wheel = (0i32, 0i32);

    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                None => break,
                Some(CaptureCmd::Arm { desktop: _, zones: wanted }) => {
                    let zones = ic.zones(&session, Default::default()).await?.response()?;
                    zones_desktop = Desktop::new(
                        zones
                            .regions()
                            .iter()
                            .map(|r| Rect::new(r.x_offset(), r.y_offset(), r.width() as i32, r.height() as i32))
                            .collect(),
                    );
                    barriers.clear();
                    let mut list = Vec::new();
                    for zone in wanted {
                        let edge = zone.edge;
                        for b in zones_desktop.zone_barriers(&zone) {
                            let id = u32::try_from(list.len() + 1).unwrap_or(u32::MAX);
                            if let Some(bid) = BarrierID::new(id) {
                                barriers.insert(id, edge);
                                list.push(Barrier::new(bid, BarrierPosition::new(b.x1, b.y1, b.x2, b.y2)));
                            }
                        }
                    }
                    let resp = ic
                        .set_pointer_barriers(&session, &list, zones.zone_set(), Default::default())
                        .await?
                        .response()?;
                    for f in resp.failed_barriers() {
                        tracing::warn!(barrier = f.get(), "barrier rejected by the compositor");
                        barriers.remove(&f.get());
                    }
                    if barriers.is_empty() {
                        return Err("the compositor rejected every edge barrier".into());
                    }
                    ic.enable(&session, Default::default()).await?;
                    let _ = events.send(CaptureEvent::Armed).await;
                }
                Some(CaptureCmd::Release { x, y }) => {
                    ic.release(
                        &session,
                        ReleaseOptions::default()
                            .set_activation_id(activation.take())
                            .set_cursor_position((f64::from(x), f64::from(y))),
                    )
                    .await?;
                }
                Some(CaptureCmd::Disarm) => {
                    ic.disable(&session, Default::default()).await?;
                }
            },
            act = activated.next() => {
                let Some(act) = act else { break };
                activation = act.activation_id();
                wheel = (0, 0);
                let (x, y) = act.cursor_position().unwrap_or((0.0, 0.0));
                let edge = match act.barrier_id() {
                    Some(ActivatedBarrier::Barrier(id)) => barriers.get(&id.get()).copied(),
                    _ => None,
                }
                .or_else(|| {
                    // Unknown barrier: decide by position.
                    [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom]
                        .into_iter()
                        .filter(|e| barriers.values().any(|b| b == e))
                        .find(|e| zones_desktop.at_edge(*e, x, y))
                });
                match edge {
                    Some(edge) => {
                        let _ = events.send(CaptureEvent::Activated { edge, x, y }).await;
                    }
                    None => {
                        ic.release(&session, ReleaseOptions::default().set_activation_id(activation.take()))
                            .await?;
                    }
                }
            }
            d = deactivated.next() => {
                if d.is_none() { break }
                activation = None;
                let _ = events.send(CaptureEvent::Deactivated).await;
            }
            ev = ei_events.next() => {
                let Some(ev) = ev else { return Err("libei connection ended".into()) };
                let ev = match ev? {
                    EiEvent::SeatAdded(seat) => {
                        seat.seat.bind_capabilities(
                            DeviceCapability::Pointer
                                | DeviceCapability::PointerAbsolute
                                | DeviceCapability::Keyboard
                                | DeviceCapability::Scroll
                                | DeviceCapability::Button,
                        );
                        context.flush()?;
                        None
                    }
                    EiEvent::Disconnected(_) => return Err("libei disconnected".into()),
                    EiEvent::PointerMotion(m) => Some(InputEvent::Motion { dx: m.dx, dy: m.dy, x: 0.0, y: 0.0 }),
                    EiEvent::Button(b) => Some(InputEvent::Button {
                        code: b.button,
                        pressed: b.state == ei::button::ButtonState::Press,
                    }),
                    EiEvent::ScrollDelta(s) => Some(InputEvent::Scroll { dx: s.dx, dy: s.dy, discrete_x: 0, discrete_y: 0 }),
                    EiEvent::ScrollDiscrete(s) => {
                        // 120 = one wheel detent.
                        wheel.0 += s.discrete_dx;
                        wheel.1 += s.discrete_dy;
                        let (cx, cy) = (wheel.0 / 120, wheel.1 / 120);
                        wheel.0 -= cx * 120;
                        wheel.1 -= cy * 120;
                        (cx != 0 || cy != 0).then_some(InputEvent::Scroll {
                            dx: 0.0,
                            dy: 0.0,
                            discrete_x: cx,
                            discrete_y: cy,
                        })
                    }
                    EiEvent::KeyboardKey(k) => keymap::hid_from_evdev(k.key).map(|usage| InputEvent::Key {
                        usage,
                        pressed: k.state == ei::keyboard::KeyState::Press,
                    }),
                    _ => None,
                };
                if let (Some(ev), Some(_)) = (ev, activation)
                    && events.try_send(CaptureEvent::Input(ev)).is_err() {
                        tracing::debug!("capture consumer is slow; event dropped");
                    }
            }
        }
    }
    // Closing the session returns input to the local desktop.
    let _ = session.close().await;
    Ok(())
}

// =================================================== remote desktop session

enum ActorMsg {
    AttachInject(mpsc::Receiver<InjectCmd>, mpsc::Sender<InjectEvent>),
    AttachClipboard(mpsc::Receiver<ClipboardCmd>, mpsc::Sender<ClipboardEvent>),
}

enum Work {
    Inject(Vec<InputEvent>),
    SetClip(ClipboardCmd),
    InjectDetached,
    ClipboardDetached,
}

/// Read a clipboard pipe to EOF. Mutter hands out a non-blocking pipe, so
/// "would block" means "not written yet": wait briefly and retry until
/// `limit` passes.
/// Read the current selection in one MIME type (None on any failure).
async fn read_selection(
    cb: &Clipboard,
    session: &ashpd::desktop::Session<RemoteDesktop>,
    mime: &str,
) -> Option<Vec<u8>> {
    let fd = match cb.selection_read(session, mime).await {
        Ok(fd) => fd,
        Err(e) => {
            tracing::debug!(mime, "clipboard read failed: {e}");
            return None;
        }
    };
    let read = tokio::task::spawn_blocking(move || {
        read_pipe(
            std::fs::File::from(std::os::fd::OwnedFd::from(fd)),
            Duration::from_secs(3),
        )
    });
    match tokio::time::timeout(Duration::from_secs(4), read).await {
        Ok(Ok(Ok(buf))) => Some(buf),
        other => {
            tracing::debug!(mime, "clipboard read failed: {other:?}");
            None
        }
    }
}

fn read_pipe(mut f: std::fs::File, limit: Duration) -> std::io::Result<Vec<u8>> {
    let deadline = std::time::Instant::now() + limit;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match f.read(&mut chunk) {
            Ok(0) => return Ok(buf),
            Ok(n) => {
                if buf.len() + n > MAX_CLIPBOARD {
                    return Err(std::io::Error::other("clipboard text too large"));
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "clipboard owner did not answer",
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

fn read_token(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() < 512)
}

fn write_token(path: &std::path::Path, token: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    let r = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(token.as_bytes()));
    if let Err(e) = r {
        tracing::warn!("could not store the remote desktop restore token: {e}");
    }
}

async fn session_actor(mut inbox: mpsc::Receiver<ActorMsg>, token_file: PathBuf) {
    let (work_tx, mut work) = mpsc::channel::<Work>(CHANNEL_CAPACITY);
    let mut inject: Option<mpsc::Sender<InjectEvent>> = None;
    let mut clip: Option<mpsc::Sender<ClipboardEvent>> = None;

    // Wait for the first attachment before asking the user anything.
    let attach = |msg: ActorMsg,
                  inject: &mut Option<mpsc::Sender<InjectEvent>>,
                  clip: &mut Option<mpsc::Sender<ClipboardEvent>>| {
        let tx = work_tx.clone();
        match msg {
            ActorMsg::AttachInject(mut rx, ev) => {
                *inject = Some(ev);
                tokio::task::spawn_local(async move {
                    while let Some(InjectCmd::Events(e)) = rx.recv().await {
                        if tx.send(Work::Inject(e)).await.is_err() {
                            return;
                        }
                    }
                    let _ = tx.send(Work::InjectDetached).await;
                });
            }
            ActorMsg::AttachClipboard(mut rx, ev) => {
                *clip = Some(ev);
                tokio::task::spawn_local(async move {
                    while let Some(cmd) = rx.recv().await {
                        if tx.send(Work::SetClip(cmd)).await.is_err() {
                            return;
                        }
                    }
                    let _ = tx.send(Work::ClipboardDetached).await;
                });
            }
        }
    };
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let Some(first) = inbox.recv().await else {
                return;
            };
            attach(first, &mut inject, &mut clip);
            let result = run_session(
                &mut inbox,
                &mut work,
                &mut inject,
                &mut clip,
                &token_file,
                &attach,
            )
            .await;
            if let Err(e) = result {
                tracing::warn!("remote desktop session: {e}");
                let msg = e.to_string();
                if let Some(i) = &inject {
                    let _ = i.send(InjectEvent::Failed(msg.clone())).await;
                }
                if let Some(c) = &clip {
                    let _ = c.send(ClipboardEvent::Failed(msg)).await;
                }
            }
        })
        .await;
}

type Attach<'a> = dyn Fn(ActorMsg, &mut Option<mpsc::Sender<InjectEvent>>, &mut Option<mpsc::Sender<ClipboardEvent>>)
    + 'a;

async fn run_session(
    inbox: &mut mpsc::Receiver<ActorMsg>,
    work: &mut mpsc::Receiver<Work>,
    inject: &mut Option<mpsc::Sender<InjectEvent>>,
    clip: &mut Option<mpsc::Sender<ClipboardEvent>>,
    token_file: &std::path::Path,
    attach: &Attach<'_>,
) -> Result<(), BoxError> {
    let rd = RemoteDesktop::new().await?;
    let cb = Clipboard::new().await.ok();
    let session = rd.create_session(Default::default()).await?;
    let token = read_token(token_file);
    rd.select_devices(
        &session,
        SelectDevicesOptions::default()
            .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref()),
    )
    .await?;
    if let Some(cb) = &cb {
        cb.request(&session, Default::default()).await?;
    }
    if token.is_none() {
        if let Some(i) = inject.as_ref() {
            let _ = i.send(InjectEvent::PermissionPending).await;
        }
        if let Some(c) = clip.as_ref() {
            let _ = c.send(ClipboardEvent::PermissionPending).await;
        }
    }
    let started = rd
        .start(&session, None, Default::default())
        .await?
        .response()?;
    if let Some(t) = started.restore_token() {
        write_token(token_file, t);
    }
    let clipboard_ok = cb.is_some() && started.is_clipboard_enabled();
    // Prefer libei (absolute pointer); the D-Bus calls are the fallback.
    let (mut eis, mut ei_events) = match connect_ei(&rd, &session).await {
        Ok((o, e)) => {
            tracing::info!(
                absolute = o.absolute(),
                devices = o.devices.len(),
                "input injection via libei"
            );
            (Some(o), Some(e))
        }
        Err(e) => {
            tracing::info!("libei not available, injecting through D-Bus: {e}");
            (None, None)
        }
    };
    let absolute = eis.as_ref().is_some_and(EiOut::absolute);
    let ready = |inject: &Option<mpsc::Sender<InjectEvent>>,
                 clip: &Option<mpsc::Sender<ClipboardEvent>>| {
        if let Some(i) = inject {
            let _ = i.try_send(InjectEvent::Ready { absolute });
        }
        if let Some(c) = clip {
            let _ = c.try_send(if clipboard_ok {
                ClipboardEvent::Ready
            } else {
                ClipboardEvent::Failed("clipboard access was not granted".into())
            });
        }
    };
    ready(inject, clip);

    let mut owner = match &cb {
        Some(cb) if clipboard_ok => Some(Box::pin(
            cb.receive_selection_owner_changed::<RemoteDesktop>()
                .await?,
        )),
        _ => None,
    };
    let mut transfers = match &cb {
        Some(cb) if clipboard_ok => Some(Box::pin(
            cb.receive_selection_transfer::<RemoteDesktop>().await?,
        )),
        _ => None,
    };
    let mut closed = Box::pin(session.receive_closed().await?);
    let current: Arc<Mutex<ClipboardCmd>> =
        Arc::new(Mutex::new(ClipboardCmd::SetText(String::new())));

    loop {
        tokio::select! {
            msg = inbox.recv() => {
                let Some(msg) = msg else { break };
                attach(msg, inject, clip);
                ready(inject, clip);
            }
            w = work.recv() => match w {
                None => break,
                Some(Work::Inject(evs)) => {
                    let sent = eis.as_mut().is_some_and(|o| o.send(&evs));
                    if !sent {
                        inject_events(&rd, &session, &evs).await?;
                    }
                }
                Some(Work::SetClip(cmd)) => {
                    if let Some(cb) = cb.as_ref().filter(|_| clipboard_ok) {
                        let mimes = offer_mimes(&cmd);
                        *current.lock().unwrap_or_else(|e| e.into_inner()) = cmd;
                        cb.set_selection(&session, SetSelectionOptions::default().set_mime_types(mimes))
                            .await?;
                    }
                }
                Some(Work::InjectDetached) => *inject = None,
                Some(Work::ClipboardDetached) => *clip = None,
            },
            ch = async { owner.as_mut()?.next().await }, if owner.is_some() => {
                let Some((_, info)) = ch else { owner = None; continue };
                tracing::debug!(own = ?info.session_is_owner(), "clipboard owner changed");
                if info.session_is_owner() == Some(true) {
                    continue;
                }
                let (Some(cb), Some(c)) = (cb.as_ref(), clip.as_ref()) else {
                    tracing::debug!(cb = cb.is_some(), clip = clip.is_some(), "clipboard change ignored: not attached");
                    continue;
                };
                // Files copied in the file manager, else an image (with
                // its text, if any), else text.
                let mimes = info.mime_types();
                let has = |m: &str| mimes.iter().any(|x| x == m);
                let text_mime = [TEXT_MIME, "text/plain", "UTF8_STRING", "STRING"]
                    .into_iter()
                    .find(|m| has(m));
                let ev = if has(GNOME_FILES_MIME) || (has(URI_LIST_MIME) && text_mime.is_none()) {
                    let mime = if has(GNOME_FILES_MIME) { GNOME_FILES_MIME } else { URI_LIST_MIME };
                    read_selection(cb, &session, mime).await.and_then(|buf| {
                        let files = parse_file_uris(&String::from_utf8_lossy(&buf));
                        (!files.is_empty()).then_some(ClipboardEvent::ChangedFiles(files))
                    })
                } else if has(PNG_MIME) {
                    match read_selection(cb, &session, PNG_MIME).await {
                        Some(png) => {
                            let text = match text_mime {
                                Some(m) => read_selection(cb, &session, m)
                                    .await
                                    .and_then(|b| String::from_utf8(b).ok()),
                                None => None,
                            };
                            Some(ClipboardEvent::ChangedImage { png, text })
                        }
                        None => None,
                    }
                } else if let Some(m) = text_mime {
                    read_selection(cb, &session, m)
                        .await
                        .and_then(|b| String::from_utf8(b).ok())
                        .map(ClipboardEvent::Changed)
                } else {
                    tracing::debug!(?mimes, "clipboard holds nothing we carry");
                    None
                };
                if let Some(ev) = ev {
                    let _ = c.try_send(ev);
                }
            }
            t = async { transfers.as_mut()?.next().await }, if transfers.is_some() => {
                let Some((_, mime, serial)) = t else { transfers = None; continue };
                let Some(cb) = cb.as_ref() else { continue };
                let data = offer_bytes(&current.lock().unwrap_or_else(|e| e.into_inner()), &mime);
                let ok = match cb.selection_write(&session, serial).await {
                    Ok(fd) => tokio::task::spawn_blocking(move || {
                        std::fs::File::from(std::os::fd::OwnedFd::from(fd)).write_all(&data)
                    })
                    .await
                    .is_ok_and(|r| r.is_ok()),
                    Err(_) => false,
                };
                let _ = cb.selection_write_done(&session, serial, ok).await;
            }
            ev = async { ei_events.as_mut()?.next().await }, if ei_events.is_some() => {
                let alive = match ev {
                    Some(Ok(ev)) => eis.as_mut().is_some_and(|o| o.handle(ev)),
                    _ => false,
                };
                if !alive {
                    tracing::warn!("libei connection ended; injecting through D-Bus");
                    eis = None;
                    ei_events = None;
                }
            }
            _ = closed.next() => return Err("the remote desktop session was closed by the system".into()),
        }
        if inject.is_none() && clip.is_none() {
            break;
        }
    }
    let _ = session.close().await;
    Ok(())
}

// ======================================================= libei (sender)

/// Injection through libei, which the RemoteDesktop portal hands out with
/// `ConnectToEIS` (GNOME 46+). Unlike the D-Bus calls it has an absolute
/// pointer, so the pointer lands exactly where the controller's virtual
/// cursor is: no drift, and the return edge matches.
struct EiOut {
    context: ei::Context,
    conn: reis::event::Connection,
    /// Devices the compositor resumed, with whether we started emulating.
    devices: Vec<reis::event::Device>,
    sequence: u32,
}

fn monotonic_us() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(t.tv_sec).unwrap_or(0) * 1_000_000 + u64::try_from(t.tv_nsec).unwrap_or(0) / 1000
}

impl EiOut {
    fn device(&self, cap: DeviceCapability) -> Option<&reis::event::Device> {
        self.devices.iter().find(|d| d.has_capability(cap))
    }

    fn absolute(&self) -> bool {
        self.device(DeviceCapability::PointerAbsolute).is_some()
    }

    /// Handle a protocol event; returns false when the connection ended.
    fn handle(&mut self, ev: EiEvent) -> bool {
        match ev {
            EiEvent::SeatAdded(seat) => {
                seat.seat.bind_capabilities(
                    DeviceCapability::Pointer
                        | DeviceCapability::PointerAbsolute
                        | DeviceCapability::Keyboard
                        | DeviceCapability::Scroll
                        | DeviceCapability::Button,
                );
            }
            EiEvent::DeviceResumed(d) => {
                let dev = d.device.clone();
                dev.device()
                    .start_emulating(self.conn.serial(), self.sequence);
                self.sequence = self.sequence.wrapping_add(1);
                tracing::debug!(name = ?dev.name(), regions = ?dev.regions(), "libei device ready");
                self.devices.retain(|x| x.device() != dev.device());
                self.devices.push(dev);
            }
            EiEvent::DevicePaused(d) => {
                self.devices.retain(|x| x.device() != d.device.device());
            }
            EiEvent::DeviceRemoved(d) => {
                self.devices.retain(|x| x.device() != d.device.device());
            }
            EiEvent::Disconnected(_) => return false,
            _ => {}
        }
        let _ = self.context.flush();
        true
    }

    /// Clamp a point into the absolute device's regions (logical pixels).
    fn clamp_abs(dev: &reis::event::Device, x: f32, y: f32) -> (f32, f32) {
        let regions = dev.regions();
        if regions.is_empty() {
            return (x.max(0.0), y.max(0.0));
        }
        let inside = |r: &reis::event::Region| {
            x >= r.x as f32
                && y >= r.y as f32
                && x < (r.x + r.width) as f32
                && y < (r.y + r.height) as f32
        };
        if regions.iter().any(inside) {
            return (x, y);
        }
        // Nearest point of the nearest region.
        regions
            .iter()
            .map(|r| {
                let cx = x.clamp(r.x as f32, (r.x + r.width) as f32 - 1.0);
                let cy = y.clamp(r.y as f32, (r.y + r.height) as f32 - 1.0);
                ((cx - x).powi(2) + (cy - y).powi(2), cx, cy)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or((x, y), |(_, cx, cy)| (cx, cy))
    }

    /// Send a batch. Returns false if a needed device is missing (the
    /// caller then falls back to the D-Bus calls).
    fn send(&mut self, evs: &[InputEvent]) -> bool {
        let mut touched: Vec<reis::event::Device> = Vec::new();
        let mut touch = |d: &reis::event::Device| {
            if !touched.iter().any(|t| t.device() == d.device()) {
                touched.push(d.clone());
            }
        };
        for ev in evs {
            match *ev {
                InputEvent::Motion { dx, dy, x, y } => {
                    if let Some(d) = self.device(DeviceCapability::PointerAbsolute)
                        && let Some(p) = d.interface::<ei::PointerAbsolute>()
                    {
                        let (x, y) = Self::clamp_abs(d, x, y);
                        p.motion_absolute(x, y);
                        touch(d);
                    } else if let Some(d) = self.device(DeviceCapability::Pointer)
                        && let Some(p) = d.interface::<ei::Pointer>()
                    {
                        p.motion_relative(dx, dy);
                        touch(d);
                    } else {
                        return false;
                    }
                }
                InputEvent::Button { code, pressed } => {
                    let Some(d) = self.device(DeviceCapability::Button) else {
                        return false;
                    };
                    let Some(b) = d.interface::<ei::Button>() else {
                        return false;
                    };
                    b.button(
                        code,
                        if pressed {
                            ei::button::ButtonState::Press
                        } else {
                            ei::button::ButtonState::Released
                        },
                    );
                    touch(d);
                }
                InputEvent::Scroll {
                    dx,
                    dy,
                    discrete_x,
                    discrete_y,
                } => {
                    let Some(d) = self.device(DeviceCapability::Scroll) else {
                        return false;
                    };
                    let Some(sc) = d.interface::<ei::Scroll>() else {
                        return false;
                    };
                    if discrete_x != 0 || discrete_y != 0 {
                        // 120 = one wheel detent.
                        sc.scroll_discrete(
                            discrete_x.saturating_mul(120),
                            discrete_y.saturating_mul(120),
                        );
                    } else if dx != 0.0 || dy != 0.0 {
                        sc.scroll(dx, dy);
                    }
                    touch(d);
                }
                InputEvent::Key { usage, pressed } => {
                    let Some(code) = keymap::evdev_from_hid(usage) else {
                        continue;
                    };
                    let Some(d) = self.device(DeviceCapability::Keyboard) else {
                        return false;
                    };
                    let Some(k) = d.interface::<ei::Keyboard>() else {
                        return false;
                    };
                    k.key(
                        code,
                        if pressed {
                            ei::keyboard::KeyState::Press
                        } else {
                            ei::keyboard::KeyState::Released
                        },
                    );
                    touch(d);
                }
            }
        }
        let now = monotonic_us();
        for d in &touched {
            d.device().frame(self.conn.serial(), now);
        }
        self.context.flush().is_ok()
    }
}

type EiStream = std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<EiEvent, reis::Error>>>>;

/// Connect libei on the RemoteDesktop session and wait (briefly) for the
/// compositor's devices.
async fn connect_ei(
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
) -> Result<(EiOut, EiStream), BoxError> {
    let fd = rd.connect_to_eis(session, Default::default()).await?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    let context = ei::Context::new(stream)?;
    context.flush()?;
    let (conn, events) = context
        .handshake_tokio("noosync", ei::handshake::ContextType::Sender)
        .await?;
    let mut events: EiStream = Box::pin(events);
    let mut out = EiOut {
        context,
        conn,
        devices: Vec::new(),
        sequence: 1,
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !(out.absolute() && out.device(DeviceCapability::Keyboard).is_some()) {
        match tokio::time::timeout_at(deadline, events.next()).await {
            Ok(Some(Ok(ev))) => {
                if !out.handle(ev) {
                    return Err("libei disconnected".into());
                }
            }
            Ok(Some(Err(e))) => return Err(e.into()),
            Ok(None) => return Err("libei connection ended".into()),
            Err(_) => break,
        }
    }
    if out.devices.is_empty() {
        return Err("libei offered no input devices".into());
    }
    Ok((out, events))
}

async fn inject_events(
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
    evs: &[InputEvent],
) -> Result<(), BoxError> {
    let mut i = 0;
    while i < evs.len() {
        match evs[i] {
            InputEvent::Motion { .. } => {
                // Coalesce consecutive motion into one call.
                let (mut dx, mut dy) = (0.0f64, 0.0f64);
                while let Some(InputEvent::Motion { dx: x, dy: y, .. }) = evs.get(i) {
                    dx += f64::from(*x);
                    dy += f64::from(*y);
                    i += 1;
                }
                rd.notify_pointer_motion(session, dx, dy, Default::default())
                    .await?;
                continue;
            }
            InputEvent::Button { code, pressed } => {
                let state = if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                rd.notify_pointer_button(session, code as i32, state, Default::default())
                    .await?;
            }
            InputEvent::Scroll {
                dx,
                dy,
                discrete_x,
                discrete_y,
            } => {
                if discrete_y != 0 {
                    rd.notify_pointer_axis_discrete(
                        session,
                        Axis::Vertical,
                        discrete_y,
                        Default::default(),
                    )
                    .await?;
                }
                if discrete_x != 0 {
                    rd.notify_pointer_axis_discrete(
                        session,
                        Axis::Horizontal,
                        discrete_x,
                        Default::default(),
                    )
                    .await?;
                }
                if discrete_x == 0 && discrete_y == 0 && (dx != 0.0 || dy != 0.0) {
                    rd.notify_pointer_axis(
                        session,
                        f64::from(dx),
                        f64::from(dy),
                        Default::default(),
                    )
                    .await?;
                }
            }
            InputEvent::Key { usage, pressed } => {
                if let Some(code) = keymap::evdev_from_hid(usage) {
                    let state = if pressed {
                        KeyState::Pressed
                    } else {
                        KeyState::Released
                    };
                    rd.notify_keyboard_keycode(session, code as i32, state, Default::default())
                        .await?;
                }
            }
        }
        i += 1;
    }
    Ok(())
}

#[cfg(test)]
mod clip_tests {
    use super::*;

    #[test]
    fn file_uris_round_trip() {
        let files = vec![
            PathBuf::from("/home/a/Ảnh chụp 1.png"),
            PathBuf::from("/tmp/x%y"),
        ];
        let cmd = ClipboardCmd::SetFiles(files.clone());
        let gnome = String::from_utf8(offer_bytes(&cmd, GNOME_FILES_MIME)).unwrap();
        assert!(gnome.starts_with("copy\nfile:///home/a/"));
        assert_eq!(parse_file_uris(&gnome), files);
        let list = String::from_utf8(offer_bytes(&cmd, URI_LIST_MIME)).unwrap();
        assert_eq!(parse_file_uris(&list), files);
    }

    #[test]
    fn only_local_absolute_files_are_accepted() {
        let t = "https://example.com/a\nfile://other-host/etc/x\nfile:///a/../etc/passwd\nfile:///ok%00\nfile://localhost/fine";
        assert_eq!(parse_file_uris(t), vec![PathBuf::from("/fine")]);
    }
}
