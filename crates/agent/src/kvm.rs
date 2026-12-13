//! Input sharing (software KVM) and clipboard sync.
//!
//! *Controller side* (this device's mouse and keyboard drive a neighbour):
//! one task owns the OS capture facility, watches the edges that have a
//! neighbour, keeps a link to every neighbour open in the background, and
//! while controlling forwards captured input with a virtual cursor that
//! decides when the pointer comes back.
//!
//! *Controlled side*: a link is only accepted from a device holding the
//! `INPUT` permission (off by default, separate from file transfer). Several
//! devices may drive this one at once (one on each side, plus a remote
//! viewer): they share one OS injector, and each session tracks and releases
//! its own pressed keys. Everything still pressed is released on leave,
//! disconnect, keepalive timeout or permission removal, so keys cannot stick.
//!
//! Clipboard text flows both ways on the same links, only to and from
//! devices holding the `CLIPBOARD` permission.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noosync_identity::DeviceId;
use noosync_input::backend::{
    CaptureCmd, CaptureEvent, ClipboardCmd, ClipboardEvent, InjectCmd, InjectEvent, InjectHandle,
};
use noosync_input::event::{PressedTracker, ReleaseChord};
use noosync_input::layout::{Step, VirtualCursor, Zone};
use noosync_input::{Desktop, InputEvent, Platform, Rect};
use noosync_ipc::{ClipboardActivity, Event, KvmInfo, KvmNeighborInfo, ScreenRect};
use noosync_network::{RecvStream, SendStream};
use noosync_permissions::Capability;
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;

use crate::{AgentError, Inner};

/// Controlled side: release everything if nothing arrives for this long
/// while the pointer is on this device.
const KEEPALIVE_TIMEOUT: Duration = Duration::from_millis(1500);
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(500);
/// Time a controlled device may spend waiting for its OS permission dialog.
const INJECT_CONSENT_TIMEOUT: Duration = Duration::from_secs(180);
/// Time to establish a link (includes the peer's OS permission dialog).
const LINK_OPEN_TIMEOUT: Duration = Duration::from_secs(200);
const ACK_EVERY: Duration = Duration::from_millis(100);
const RTT_WINDOW: usize = 2000;

pub(crate) struct KvmState {
    platform: Arc<dyn Platform>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    info: Mutex<KvmInfo>,
    rtts: Mutex<VecDeque<f64>>,
    problems: Mutex<HashMap<DeviceId, Option<String>>>,
    /// Monitors: this device's, and each neighbour's from its last link.
    local_displays: Mutex<Vec<Rect>>,
    peer_displays: Mutex<HashMap<DeviceId, Vec<Rect>>>,
    injector: tokio::sync::Mutex<Option<Arc<Injector>>>,
    controllers: Mutex<HashMap<DeviceId, watch::Sender<bool>>>,
    clip: ClipHub,
    /// Open links per peer (both directions); the clipboard rides on them.
    links_up: Mutex<HashMap<DeviceId, usize>>,
    clip_last: Mutex<Option<ClipboardActivity>>,
    /// Wakes links waiting to reconnect (network change, resume from sleep).
    retry_now: tokio::sync::Notify,
}

pub(crate) struct Injector {
    handle: InjectHandle,
    absolute: bool,
}

struct ClipHub {
    cmd: Mutex<Option<mpsc::Sender<ClipboardCmd>>>,
    /// Local clipboard changes, fanned out to every link.
    out: broadcast::Sender<Arc<ClipItem>>,
    /// Hash of the content last applied from a peer (loop prevention).
    last_applied: Mutex<Option<u64>>,
    /// Text last copied on this computer (for "send copied link").
    last_local_text: Mutex<Option<String>>,
}

/// What was copied.
#[derive(Debug)]
enum ClipItem {
    Text(String),
    /// PNG bytes, and the text copied with them.
    Image {
        png: Vec<u8>,
        text: Option<String>,
    },
    Files(Vec<std::path::PathBuf>),
}

impl ClipItem {
    /// Short description for the log (never the content itself).
    fn describe(&self) -> String {
        match self {
            Self::Text(t) => format!("text ({} bytes)", t.len()),
            Self::Image { png, text } => format!(
                "image ({} KiB{})",
                png.len() / 1024,
                if text.is_some() { ", with text" } else { "" }
            ),
            Self::Files(f) => format!("{} file(s)", f.len()),
        }
    }

    /// Same content gives the same value on one machine. Files compare by
    /// name and size, so the copies delivered here match what was sent.
    fn fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        match self {
            Self::Text(t) => (0u8, t).hash(&mut h),
            Self::Image { png, text } => (1u8, png, text).hash(&mut h),
            Self::Files(paths) => {
                let mut v: Vec<(String, u64)> = paths
                    .iter()
                    .map(|p| {
                        let name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let size = std::fs::metadata(p)
                            .ok()
                            .filter(|m| m.is_file())
                            .map_or(0, |m| m.len());
                        (name, size)
                    })
                    .collect();
                v.sort();
                (2u8, v).hash(&mut h);
            }
        }
        h.finish()
    }
}

impl KvmState {
    pub fn new(platform: Arc<dyn Platform>) -> Self {
        let (out, _) = broadcast::channel(16);
        Self {
            info: Mutex::new(KvmInfo {
                backend: platform.name().to_string(),
                supported: platform.name() != "unsupported",
                state: "off".into(),
                ..KvmInfo::default()
            }),
            platform,
            task: Mutex::default(),
            rtts: Mutex::default(),
            problems: Mutex::default(),
            local_displays: Mutex::default(),
            peer_displays: Mutex::default(),
            injector: tokio::sync::Mutex::new(None),
            controllers: Mutex::default(),
            links_up: Mutex::default(),
            clip_last: Mutex::default(),
            retry_now: tokio::sync::Notify::new(),
            clip: ClipHub {
                cmd: Mutex::default(),
                out,
                last_applied: Mutex::default(),
                last_local_text: Mutex::default(),
            },
        }
    }

    fn update(&self, f: impl FnOnce(&mut KvmInfo)) {
        f(&mut self.info.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn record_rtt(&self, ms: f64) {
        let mut r = self.rtts.lock().unwrap_or_else(|e| e.into_inner());
        if r.len() == RTT_WINDOW {
            r.pop_front();
        }
        r.push_back(ms);
    }

    fn set_problem(&self, peer: DeviceId, problem: Option<String>) {
        self.problems
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer, problem);
    }

    /// Current monitor layout (empty if unknown).
    pub fn displays(&self) -> Desktop {
        self.platform.displays().unwrap_or_default()
    }

    /// End the session of a controller that lost the `INPUT` permission.
    pub fn drop_controller(&self, peer: DeviceId) {
        if let Some(stop) = self
            .controllers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&peer)
        {
            let _ = stop.send(true);
        }
    }
}

impl Inner {
    pub fn kvm_info(&self) -> KvmInfo {
        let cfg = self.cfg().kvm;
        let mut info = self
            .kvm
            .info
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        info.enabled = cfg.enabled;
        info.clipboard = cfg.clipboard;
        info.pointer_speed = cfg.pointer_speed;
        info.scroll_speed = cfg.scroll_speed;
        info.invert_scroll = cfg.invert_scroll;
        let rects = |v: &[Rect]| {
            v.iter()
                .map(|r| ScreenRect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                })
                .collect::<Vec<_>>()
        };
        info.displays = rects(
            &self
                .kvm
                .local_displays
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let peer_displays = self
            .kvm
            .peer_displays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let problems = self
            .kvm
            .problems
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        info.neighbors = cfg
            .neighbors
            .iter()
            .map(|n| {
                let id = n.device_id.parse::<DeviceId>().ok();
                let name = id
                    .and_then(|id| self.trust.get(id).ok().flatten())
                    .map_or_else(|| n.device_id.clone(), |d| d.name);
                let problem = id.and_then(|id| problems.get(&id).cloned());
                KvmNeighborInfo {
                    device_id: n.device_id.clone(),
                    name,
                    edge: n.edge.clone(),
                    start: n.start,
                    end: n.end,
                    displays: id
                        .and_then(|id| peer_displays.get(&id))
                        .map(|d| rects(d))
                        .unwrap_or_default(),
                    ready: matches!(problem, Some(None)),
                    problem: problem.flatten(),
                }
            })
            .collect();
        let mut r: Vec<f64> = self
            .kvm
            .rtts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        r.sort_by(f64::total_cmp);
        info.rtt_samples = u32::try_from(r.len()).unwrap_or(u32::MAX);
        let pct = |p: f64| {
            r.get(((r.len() as f64 - 1.0) * p).round() as usize)
                .copied()
        };
        info.rtt_p50_ms = pct(0.5);
        info.rtt_p95_ms = pct(0.95);
        let up: Vec<DeviceId> = self
            .kvm
            .links_up
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(p, _)| *p)
            .collect();
        info.clipboard_peers = up
            .into_iter()
            .filter(|p| clipboard_allowed(self, *p))
            .map(|p| p.to_string())
            .collect();
        info.clipboard_peers.sort();
        info.clipboard_last = self
            .kvm
            .clip_last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        info
    }

    /// Remember the last clipboard activity and tell the UI.
    fn clipboard_activity(&self, direction: &str, peer: Option<DeviceId>, what: String) {
        *self.kvm.clip_last.lock().unwrap_or_else(|e| e.into_inner()) = Some(ClipboardActivity {
            direction: direction.into(),
            device_id: peer.map(|p| p.to_string()),
            what,
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0)),
        });
        self.kvm_changed();
    }

    fn kvm_changed(&self) {
        self.emit(Event::KvmChanged(self.kvm_info()));
    }

    pub(crate) fn now_us(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}

/// (Re)start the controller task according to the current configuration.
pub fn reconfigure(inner: &Arc<Inner>) {
    // Learn this device's monitors for the layout editor even while input
    // sharing is off (display enumeration may block on D-Bus).
    if inner
        .kvm
        .local_displays
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty()
        && let Ok(rt) = tokio::runtime::Handle::try_current()
    {
        let inner2 = inner.clone();
        rt.spawn(async move {
            let probe = inner2.clone();
            if let Ok(Ok(d)) =
                tokio::task::spawn_blocking(move || probe.kvm.platform.displays()).await
            {
                *inner2
                    .kvm
                    .local_displays
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = d.monitors;
                inner2.kvm_changed();
            }
        });
    }
    let mut task = inner.kvm.task.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = task.take() {
        t.abort();
    }
    inner
        .kvm
        .problems
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let cfg = inner.cfg().kvm;
    if cfg.enabled && !cfg.neighbors.is_empty() {
        inner.kvm.update(|i| {
            i.state = "starting".into();
            i.message = None;
            i.controlling = None;
        });
        *task = Some(tokio::spawn(controller(inner.clone())));
    } else {
        inner.kvm.update(|i| {
            i.state = "off".into();
            i.message = None;
            i.controlling = None;
        });
    }
    drop(task);
    inner.kvm_changed();
}

// ===================================================================== wire

pub(crate) fn rects_to_pb(d: &Desktop) -> Vec<pb::DisplayRect> {
    d.monitors
        .iter()
        .map(|r| pb::DisplayRect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        })
        .collect()
}

fn rects_from_pb(v: &[pb::DisplayRect]) -> Desktop {
    Desktop::new(
        v.iter()
            .filter(|r| r.w > 0 && r.h > 0 && r.w <= 65_536 && r.h <= 65_536)
            .take(32)
            .map(|r| Rect::new(r.x, r.y, r.w, r.h))
            .collect(),
    )
}

fn event_to_pb(ev: &InputEvent) -> pb::InputEventMsg {
    use pb::input_event_msg::Kind;
    let kind = match *ev {
        InputEvent::Motion { dx, dy, x, y } => Kind::Motion(pb::InputMotion { dx, dy, x, y }),
        InputEvent::Button { code, pressed } => Kind::Button(pb::InputButton { code, pressed }),
        InputEvent::Scroll {
            dx,
            dy,
            discrete_x,
            discrete_y,
        } => Kind::Scroll(pb::InputScroll {
            dx,
            dy,
            discrete_x,
            discrete_y,
        }),
        InputEvent::Key { usage, pressed } => Kind::Key(pb::InputKey { usage, pressed }),
    };
    pb::InputEventMsg { kind: Some(kind) }
}

pub(crate) fn event_from_pb(m: &pb::InputEventMsg) -> Option<InputEvent> {
    use pb::input_event_msg::Kind;
    let finite = |v: f32| v.is_finite().then_some(v);
    Some(match m.kind.as_ref()? {
        Kind::Motion(m) => InputEvent::Motion {
            dx: finite(m.dx)?,
            dy: finite(m.dy)?,
            x: finite(m.x)?,
            y: finite(m.y)?,
        },
        Kind::Button(b) => InputEvent::Button {
            code: b.code,
            pressed: b.pressed,
        },
        Kind::Scroll(s) => InputEvent::Scroll {
            dx: finite(s.dx)?,
            dy: finite(s.dy)?,
            discrete_x: s.discrete_x.clamp(-100, 100),
            discrete_y: s.discrete_y.clamp(-100, 100),
        },
        Kind::Key(k) => InputEvent::Key {
            usage: k.usage,
            pressed: k.pressed,
        },
    })
}

// ================================================================ clipboard

/// Start the local clipboard facility once (it may show an OS dialog).
fn ensure_clipboard(inner: &Arc<Inner>) {
    if !inner.cfg().kvm.clipboard {
        return;
    }
    let mut cmd = inner.kvm.clip.cmd.lock().unwrap_or_else(|e| e.into_inner());
    if cmd.as_ref().is_some_and(|c| !c.is_closed()) {
        return;
    }
    let handle = match inner.kvm.platform.start_clipboard() {
        Ok(h) => h,
        Err(e) => {
            tracing::info!("clipboard sync unavailable: {e}");
            return;
        }
    };
    *cmd = Some(handle.cmd);
    clean_clipboard_cache(inner);
    let mut events = handle.events;
    let inner = inner.clone();
    tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            match ev {
                ClipboardEvent::Changed(_)
                | ClipboardEvent::ChangedImage { .. }
                | ClipboardEvent::ChangedFiles(_) => {
                    let cfg = inner.cfg().kvm;
                    if let ClipboardEvent::Changed(t) = &ev {
                        *inner
                            .kvm
                            .clip
                            .last_local_text
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(t.clone());
                    }
                    let item = match ev {
                        ClipboardEvent::Changed(t) if t.len() <= cfg.clipboard_max_bytes => {
                            ClipItem::Text(t)
                        }
                        ClipboardEvent::ChangedImage { png, text }
                            if png.len() <= cfg.clipboard_image_max_bytes =>
                        {
                            let text = text
                                .filter(|t| !t.is_empty() && t.len() <= cfg.clipboard_max_bytes);
                            ClipItem::Image { png, text }
                        }
                        // Too big a picture: the text alone still goes.
                        ClipboardEvent::ChangedImage { text: Some(t), .. }
                            if !t.is_empty() && t.len() <= cfg.clipboard_max_bytes =>
                        {
                            ClipItem::Text(t)
                        }
                        ClipboardEvent::ChangedFiles(f) if !f.is_empty() => ClipItem::Files(f),
                        _ => continue,
                    };
                    let fp = if matches!(item, ClipItem::Files(_)) {
                        let item = Arc::new(item);
                        let it = item.clone();
                        let fp = tokio::task::spawn_blocking(move || it.fingerprint())
                            .await
                            .unwrap_or(0);
                        (fp, item)
                    } else {
                        (item.fingerprint(), Arc::new(item))
                    };
                    let applied = *inner
                        .kvm
                        .clip
                        .last_applied
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if applied != Some(fp.0) {
                        tracing::info!(what = fp.1.describe(), "local clipboard changed; sending");
                        let what = fp.1.describe();
                        let sent = inner.kvm.clip.out.send(fp.1).is_ok();
                        inner.clipboard_activity(
                            if sent { "sent" } else { "not_sent" },
                            None,
                            what,
                        );
                    }
                }
                ClipboardEvent::PermissionPending => {
                    tracing::info!("waiting for the OS clipboard permission dialog");
                }
                ClipboardEvent::Ready => tracing::debug!("clipboard sync ready"),
                ClipboardEvent::Failed(e) => tracing::warn!("clipboard: {e}"),
            }
        }
    });
}

/// `CLIPBOARD` was just granted to `peer`: if an input link with it is
/// already up (either direction), start clipboard sync now instead of at the
/// next link.
pub(crate) fn clipboard_granted(inner: &Arc<Inner>, peer: DeviceId) {
    let controlled = inner
        .kvm
        .controllers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&peer);
    let controlling = matches!(
        inner
            .kvm
            .problems
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&peer),
        Some(None)
    );
    if controlled || controlling {
        ensure_clipboard(inner);
    }
}

fn clipboard_allowed(inner: &Inner, peer: DeviceId) -> bool {
    inner.cfg().kvm.clipboard
        && matches!(
            inner.trust.authorize(peer, Capability::Clipboard),
            Ok(Ok(_))
        )
}

fn apply_remote_clipboard(inner: &Inner, peer: DeviceId, item: ClipItem) {
    let cfg = inner.cfg().kvm;
    let fits = match &item {
        ClipItem::Text(t) => t.len() <= cfg.clipboard_max_bytes,
        ClipItem::Image { png, .. } => {
            png.len() <= cfg.clipboard_image_max_bytes && png.starts_with(b"\x89PNG")
        }
        ClipItem::Files(f) => !f.is_empty(),
    };
    if !fits || !clipboard_allowed(inner, peer) {
        tracing::info!(peer = %peer.short(), what = item.describe(), fits, "clipboard from peer not applied");
        inner.clipboard_activity("refused", Some(peer), item.describe());
        return;
    }
    tracing::info!(peer = %peer.short(), what = item.describe(), "clipboard from peer applied");
    inner.clipboard_activity("received", Some(peer), item.describe());
    *inner
        .kvm
        .clip
        .last_applied
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(item.fingerprint());
    if let Some(cmd) = inner
        .kvm
        .clip
        .cmd
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        let cmd_item = match item {
            ClipItem::Text(t) => ClipboardCmd::SetText(t),
            ClipItem::Image { png, text } => ClipboardCmd::SetImage { png, text },
            ClipItem::Files(f) => ClipboardCmd::SetFiles(f),
        };
        let _ = cmd.try_send(cmd_item);
    }
}

/// Something dragged to an edge and dropped there: files go as a transfer,
/// a web address opens on the peer (moving a browser tab), text lands on
/// its clipboard. Nothing dropped is ever opened or run here.
async fn deliver_drop(
    inner: Arc<Inner>,
    peer: DeviceId,
    data: noosync_input::backend::DropData,
    link_out: Option<mpsc::Sender<pb::Envelope>>,
) {
    let mut done = Vec::new();
    if !data.files.is_empty() {
        match crate::transfers::start_send(&inner, peer, data.files.clone()).await {
            Ok(_) => done.push(format!("{} file(s)", data.files.len())),
            Err(e) => tracing::warn!("dropped files not sent: {e}"),
        }
    }
    if let Some(url) = &data.url {
        match crate::links::send(&inner, peer, url, None).await {
            Ok(()) => done.push("a link".into()),
            Err(e) => tracing::warn!("dropped link not sent: {e}"),
        }
    }
    if let (Some(text), Some(out)) = (&data.text, &link_out)
        && data.url.is_none()
        && clipboard_allowed(&inner, peer)
        && text.len() <= inner.cfg().kvm.clipboard_max_bytes
    {
        let env = pb::Envelope::new(Body::ClipboardText(pb::ClipboardText {
            text: text.clone(),
        }));
        if out.send(env).await.is_ok() {
            done.push("text (on its clipboard)".into());
        }
    }
    tracing::info!(peer = %peer.short(), sent = ?done, "drop delivered");
    inner.kvm.update(|i| {
        i.message = Some(if done.is_empty() {
            "Nothing from the drop could be sent.".into()
        } else {
            format!("Sent {} to the other device.", done.join(", "))
        })
    });
    inner.kvm_changed();
}

/// Put `text` on `peer`'s clipboard (over the input link's clipboard sync).
pub(crate) fn send_text(inner: &Inner, peer: DeviceId, text: String) -> Result<(), AgentError> {
    if !clipboard_allowed(inner, peer) {
        return Err(AgentError::Invalid(
            "clipboard sharing with that device is off or not allowed".into(),
        ));
    }
    if text.len() > inner.cfg().kvm.clipboard_max_bytes {
        return Err(AgentError::Invalid(
            "the text is too long for the clipboard".into(),
        ));
    }
    inner
        .kvm
        .clip
        .out
        .send(Arc::new(ClipItem::Text(text)))
        .map(|_| ())
        .map_err(|_| AgentError::Invalid("no input link to that device is open".into()))
}

/// The text last copied on this computer (while clipboard sync runs).
pub(crate) fn last_copied_text(inner: &Inner) -> Option<String> {
    inner
        .kvm
        .clip
        .last_local_text
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Files copied on `peer` arrived here (a "clipboard" transfer): offer them
/// on the local clipboard, so Paste in the file manager gives them.
pub(crate) fn apply_remote_files(inner: &Inner, peer: DeviceId, files: Vec<std::path::PathBuf>) {
    tracing::info!(
        count = files.len(),
        "copied files arrived; placing them on the clipboard"
    );
    apply_remote_clipboard(inner, peer, ClipItem::Files(files));
}

/// Remove delivered copies older than a day.
fn clean_clipboard_cache(inner: &Inner) {
    let dir = inner.paths.data_dir.join("clipboard");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let day = std::time::Duration::from_secs(24 * 3600);
    for e in rd.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        // Only plain directories named by transfer id (no symlinks).
        if old && e.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

// ===================================================================== link

/// Pump one link: write queued envelopes and local clipboard changes, read
/// the peer's envelopes (clipboard handled here, the rest forwarded).
/// Returns when either direction ends.
async fn run_link(
    inner: Arc<Inner>,
    peer: DeviceId,
    mut send: SendStream,
    mut recv: RecvStream,
    mut out: mpsc::Receiver<pb::Envelope>,
    inbound: mpsc::Sender<Body>,
) {
    let _up = LinkUp::new(inner.clone(), peer);
    let mut clip = inner.kvm.clip.out.subscribe();
    let writer = async {
        loop {
            let env = tokio::select! {
                env = out.recv() => match env {
                    Some(env) => env,
                    None => break,
                },
                item = clip.recv() => match item {
                    Ok(item) if clipboard_allowed(&inner, peer) => match &*item {
                        ClipItem::Text(t) => pb::Envelope::new(Body::ClipboardText(pb::ClipboardText { text: t.clone() })),
                        ClipItem::Image { png, text } => pb::Envelope::new(Body::ClipboardImage(pb::ClipboardImage {
                            png: png.clone(),
                            text: text.clone().unwrap_or_default(),
                        })),
                        ClipItem::Files(files) => {
                            // Sent ahead as a transfer, so Paste there is instant.
                            let (inner, files) = (inner.clone(), files.clone());
                            let max = inner.cfg().kvm.clipboard_files_max_bytes;
                            tokio::spawn(async move {
                                if !matches!(inner.trust.authorize(peer, Capability::Transfer), Ok(Ok(_))) {
                                    return;
                                }
                                if let Err(e) = crate::transfers::start_send_purpose(&inner, peer, files, "clipboard", max).await {
                                    tracing::info!("copied files not sent: {e}");
                                }
                            });
                            continue;
                        }
                    },
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            if write_envelope(&mut send, &env).await.is_err() {
                break;
            }
        }
        let _ = send.finish();
    };
    let reader = async {
        while let Ok(env) = read_envelope(&mut recv).await {
            match env.body {
                Some(Body::ClipboardText(c)) => {
                    apply_remote_clipboard(&inner, peer, ClipItem::Text(c.text))
                }
                Some(Body::ClipboardImage(c)) => apply_remote_clipboard(
                    &inner,
                    peer,
                    ClipItem::Image {
                        png: c.png,
                        text: Some(c.text).filter(|t| !t.is_empty()),
                    },
                ),
                Some(body) => {
                    if inbound.send(body).await.is_err() {
                        break;
                    }
                }
                None => {}
            }
        }
    };
    tokio::select! {
        () = writer => {}
        () = reader => {}
    }
}

/// Counts a link as up while alive, so the UI can show who the clipboard
/// syncs with.
struct LinkUp {
    inner: Arc<Inner>,
    peer: DeviceId,
}

impl LinkUp {
    fn new(inner: Arc<Inner>, peer: DeviceId) -> Self {
        *inner
            .kvm
            .links_up
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(peer)
            .or_default() += 1;
        inner.kvm_changed();
        Self { inner, peer }
    }
}

impl Drop for LinkUp {
    fn drop(&mut self) {
        {
            let mut m = self
                .inner
                .kvm
                .links_up
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(n) = m.get_mut(&self.peer) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    m.remove(&self.peer);
                }
            }
        }
        self.inner.kvm_changed();
    }
}

// =========================================================== controlled side

/// Serve an `InputOpen` from a device that holds the `INPUT` permission.
pub async fn serve_input(
    inner: Arc<Inner>,
    peer: DeviceId,
    mut send: SendStream,
    recv: RecvStream,
    _open: pb::InputOpen,
) -> Result<(), AgentError> {
    let injector = match acquire_injector(&inner).await {
        Ok(i) => i,
        Err((code, msg)) => {
            write_envelope(&mut send, &pb::Envelope::error(code, msg)).await?;
            let _ = send.finish();
            return Ok(());
        }
    };
    let injector = &*injector;
    let desktop = inner.kvm.platform.displays().unwrap_or_default();
    write_envelope(
        &mut send,
        &pb::Envelope::new(Body::InputAccept(pb::InputAccept {
            displays: rects_to_pb(&desktop),
            absolute: injector.absolute,
        })),
    )
    .await?;

    let (stop_tx, mut stop_rx) = watch::channel(false);
    inner
        .kvm
        .controllers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(peer, stop_tx);
    inner.kvm.update(|i| {
        i.controlled_by.retain(|d| *d != peer.to_string());
        i.controlled_by.push(peer.to_string());
        i.message = None;
    });
    inner.kvm_changed();
    let _ = inner.trust.audit(Some(peer), "input_session", "started");
    if inner
        .trust
        .authorize(peer, Capability::Clipboard)
        .is_ok_and(|r| r.is_ok())
    {
        ensure_clipboard(&inner);
    }

    let (out_tx, out_rx) = mpsc::channel(64);
    let (in_tx, mut in_rx) = mpsc::channel(256);
    let link = tokio::spawn(run_link(inner.clone(), peer, send, recv, out_rx, in_tx));
    let mut tracker = PressedTracker::default();
    let mut entered = false;
    let reason = loop {
        let wait = if entered {
            KEEPALIVE_TIMEOUT
        } else {
            Duration::from_secs(3600)
        };
        let body = tokio::select! {
            r = tokio::time::timeout(wait, in_rx.recv()) => match r {
                Ok(Some(body)) => body,
                Ok(None) => break "link closed",
                Err(_) => {
                    tracing::warn!(peer = %peer.short(), "input keepalive timeout; releasing keys");
                    release(injector, &mut tracker).await;
                    entered = false;
                    continue;
                }
            },
            _ = stop_rx.changed() => break "permission removed",
        };
        match body {
            Body::InputEnter(_) => entered = true,
            Body::InputLeave(_) => {
                release(injector, &mut tracker).await;
                entered = false;
            }
            Body::InputBatch(batch) => {
                entered = true;
                let events: Vec<InputEvent> = batch
                    .events
                    .iter()
                    .take(4096)
                    .filter_map(event_from_pb)
                    .collect();
                for ev in &events {
                    tracker.observe(ev);
                }
                if injector
                    .handle
                    .cmd
                    .send(InjectCmd::Events(events))
                    .await
                    .is_err()
                {
                    break "input injection stopped";
                }
                if batch.want_ack {
                    let _ = out_tx.try_send(pb::Envelope::new(Body::InputAck(pb::InputAck {
                        sent_us: batch.sent_us,
                    })));
                }
            }
            Body::InputKeepalive(_) => {}
            _ => {}
        }
    };
    release(injector, &mut tracker).await;
    drop(out_tx);
    link.abort();
    inner
        .kvm
        .controllers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&peer);
    inner
        .kvm
        .update(|i| i.controlled_by.retain(|d| *d != peer.to_string()));
    inner.kvm_changed();
    let _ = inner
        .trust
        .audit(Some(peer), "input_session", &format!("ended: {reason}"));
    tracing::info!(peer = %peer.short(), reason, "input session ended");
    Ok(())
}

/// The OS input injector, started on first use and shared by every device
/// that drives this one (KVM neighbours on any side and remote viewers).
/// Each session keeps its own pressed-key tracker and releases only its own
/// keys, so sessions do not disturb each other.
pub(crate) async fn acquire_injector(
    inner: &Arc<Inner>,
) -> Result<Arc<Injector>, (pb::ErrorCode, String)> {
    // Held only while starting (which may wait for the OS dialog), so a
    // second device waits for that dialog instead of opening another one.
    let mut slot = inner.kvm.injector.lock().await;
    if let Some(i) = slot.as_ref()
        && !i.handle.cmd.is_closed()
    {
        return Ok(i.clone());
    }
    *slot = None;
    match start_injector(inner).await {
        Ok(i) => {
            let i = Arc::new(i);
            *slot = Some(i.clone());
            Ok(i)
        }
        Err(msg) => {
            inner.kvm.update(|i| i.message = Some(msg.clone()));
            inner.kvm_changed();
            Err((pb::ErrorCode::InputUnavailable, msg))
        }
    }
}

impl Injector {
    /// Whether the backend places the pointer at `x`/`y` (else it moves by deltas).
    pub(crate) fn absolute(&self) -> bool {
        self.absolute
    }

    /// Returns false when the OS facility stopped.
    pub(crate) async fn send(&self, events: Vec<InputEvent>) -> bool {
        self.handle
            .cmd
            .send(InjectCmd::Events(events))
            .await
            .is_ok()
    }
}

pub(crate) async fn release(injector: &Injector, tracker: &mut PressedTracker) {
    let rel = tracker.drain_releases();
    if !rel.is_empty() {
        let _ = injector.handle.cmd.send(InjectCmd::Events(rel)).await;
    }
}

async fn start_injector(inner: &Arc<Inner>) -> Result<Injector, String> {
    let mut handle = inner
        .kvm
        .platform
        .start_inject()
        .map_err(|e| e.to_string())?;
    let deadline = tokio::time::Instant::now() + INJECT_CONSENT_TIMEOUT;
    loop {
        match tokio::time::timeout_at(deadline, handle.events.recv()).await {
            Ok(Some(InjectEvent::Ready { absolute })) => return Ok(Injector { handle, absolute }),
            Ok(Some(InjectEvent::PermissionPending)) => {
                inner.kvm.update(|i| {
                    i.message = Some(
                        "Another device wants to use this computer's mouse and keyboard: \
                         answer the system permission dialog."
                            .into(),
                    );
                });
                inner.kvm_changed();
            }
            Ok(Some(InjectEvent::Failed(e))) => return Err(format!("input injection failed: {e}")),
            Ok(None) => return Err("input injection stopped".into()),
            Err(_) => return Err("the system permission dialog was not answered".into()),
        }
    }
}

// =========================================================== controller side

/// A ready link to a neighbour.
struct Link {
    out: mpsc::Sender<pb::Envelope>,
    desktop: Desktop,
}

enum LinkMsg {
    Up(DeviceId, Link),
    Down(DeviceId, String),
    Body(Body),
}

/// Keep a link to `peer` open, reconnecting with backoff.
async fn neighbor_link(
    inner: Arc<Inner>,
    peer: DeviceId,
    local: Desktop,
    tx: mpsc::Sender<LinkMsg>,
) {
    let mut backoff = Duration::from_secs(2);
    loop {
        match tokio::time::timeout(LINK_OPEN_TIMEOUT, open_link(&inner, peer, &local)).await {
            Ok(Ok((send, recv, desktop))) => {
                backoff = Duration::from_secs(2);
                let (out_tx, out_rx) = mpsc::channel(256);
                let (in_tx, mut in_rx) = mpsc::channel(256);
                if tx
                    .send(LinkMsg::Up(
                        peer,
                        Link {
                            out: out_tx,
                            desktop,
                        },
                    ))
                    .await
                    .is_err()
                {
                    return;
                }
                if inner
                    .trust
                    .authorize(peer, Capability::Clipboard)
                    .is_ok_and(|r| r.is_ok())
                {
                    ensure_clipboard(&inner);
                }
                let fwd = async {
                    while let Some(b) = in_rx.recv().await {
                        if tx.send(LinkMsg::Body(b)).await.is_err() {
                            break;
                        }
                    }
                };
                tokio::join!(
                    run_link(inner.clone(), peer, send, recv, out_rx, in_tx),
                    fwd
                );
                if tx
                    .send(LinkMsg::Down(peer, "connection lost".into()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Ok(Err(e)) => {
                if tx.send(LinkMsg::Down(peer, e.to_string())).await.is_err() {
                    return;
                }
                if matches!(
                    e,
                    AgentError::Peer {
                        code: pb::ErrorCode::Unauthorized,
                        ..
                    }
                ) {
                    backoff = Duration::from_secs(15);
                }
            }
            Err(_) => {
                if tx
                    .send(LinkMsg::Down(peer, "no answer".into()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
            // The network came back or changed: try at once.
            _ = inner.kvm.retry_now.notified() => backoff = Duration::from_secs(2),
        }
    }
}

impl KvmState {
    /// Make every link that is waiting to reconnect try again now.
    pub fn retry_links_now(&self) {
        self.retry_now.notify_waiters();
    }
}

async fn open_link(
    inner: &Arc<Inner>,
    peer: DeviceId,
    local: &Desktop,
) -> Result<(SendStream, RecvStream, Desktop), AgentError> {
    let conn = crate::connections::connect_to(inner, peer).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    write_envelope(
        &mut send,
        &pb::Envelope::new(Body::InputOpen(pb::InputOpen {
            displays: rects_to_pb(local),
        })),
    )
    .await?;
    let env = read_envelope(&mut recv).await?;
    match env.body {
        Some(Body::InputAccept(a)) => {
            let desktop = rects_from_pb(&a.displays);
            if desktop.is_empty() {
                return Err(AgentError::Invalid("peer reported no displays".into()));
            }
            Ok((send, recv, desktop))
        }
        Some(Body::Error(e)) => Err(AgentError::Peer {
            code: pb::ErrorCode::try_from(e.code).unwrap_or(pb::ErrorCode::Unspecified),
            message: e.message,
        }),
        _ => Err(AgentError::Invalid(
            "unexpected answer to input request".into(),
        )),
    }
}

struct Active {
    peer: DeviceId,
    zone: Zone,
    cursor: VirtualCursor,
    last_ack: tokio::time::Instant,
}

fn neighbor_zones(inner: &Inner) -> Vec<(Zone, DeviceId)> {
    inner
        .cfg()
        .kvm
        .neighbors
        .iter()
        .filter_map(|n| {
            let zone = Zone {
                edge: n.edge.parse().ok()?,
                start: n.start,
                end: n.end,
            }
            .normalized();
            Some((zone, n.device_id.parse().ok()?))
        })
        .collect()
}

/// Pointer settings applied to input sent to other devices.
#[derive(Clone, Copy)]
struct PointerTuning {
    speed: f32,
    scroll: f32,
    invert: bool,
    /// Fractional wheel clicks carried to the next event.
    carry: (f32, f32),
}

impl PointerTuning {
    fn from_config(c: &noosync_core::KvmConfig) -> Self {
        Self {
            speed: c.pointer_speed,
            scroll: c.scroll_speed,
            invert: c.invert_scroll,
            carry: (0.0, 0.0),
        }
    }

    fn motion(&self, dx: f32, dy: f32) -> (f32, f32) {
        (dx * self.speed, dy * self.speed)
    }

    fn scroll(&mut self, ev: InputEvent) -> InputEvent {
        let InputEvent::Scroll {
            dx,
            dy,
            discrete_x,
            discrete_y,
        } = ev
        else {
            return ev;
        };
        let k = if self.invert {
            -self.scroll
        } else {
            self.scroll
        };
        if (k - 1.0).abs() < f32::EPSILON {
            return ev;
        }
        let (fx, fy) = (
            discrete_x as f32 * k + self.carry.0,
            discrete_y as f32 * k + self.carry.1,
        );
        let (rx, ry) = (fx.trunc(), fy.trunc());
        self.carry = (fx - rx, fy - ry);
        InputEvent::Scroll {
            dx: dx * k,
            dy: dy * k,
            discrete_x: rx as i32,
            discrete_y: ry as i32,
        }
    }
}

async fn controller(inner: Arc<Inner>) {
    let fail = |msg: String| {
        tracing::warn!("input sharing: {msg}");
        inner.kvm.update(|i| {
            i.state = "error".into();
            i.message = Some(msg);
        });
        inner.kvm_changed();
    };
    let neighbors = neighbor_zones(&inner);
    let mut tune = PointerTuning::from_config(&inner.cfg().kvm);
    let local = match inner.kvm.platform.displays() {
        Ok(d) if !d.is_empty() => d,
        Ok(_) => return fail("no displays found".into()),
        Err(e) => return fail(e.to_string()),
    };
    *inner
        .kvm
        .local_displays
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = local.monitors.clone();
    let mut capture = match inner.kvm.platform.start_capture() {
        Ok(c) => c,
        Err(e) => return fail(e.to_string()),
    };
    let zones: Vec<Zone> = neighbors.iter().map(|(z, _)| *z).collect();
    if capture
        .cmd
        .send(CaptureCmd::Arm {
            desktop: local.clone(),
            zones,
        })
        .await
        .is_err()
    {
        return fail("input capture stopped".into());
    }

    let (link_tx, mut link_rx) = mpsc::channel(64);
    let mut tasks = JoinSet::new();
    for (_, peer) in &neighbors {
        tasks.spawn(neighbor_link(
            inner.clone(),
            *peer,
            local.clone(),
            link_tx.clone(),
        ));
    }
    drop(link_tx);
    let mut links: HashMap<DeviceId, Link> = HashMap::new();
    let mut active: Option<Active> = None;
    let mut chord = ReleaseChord::default();
    let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            ev = capture.events.recv() => {
                let Some(ev) = ev else { return fail("input capture stopped".into()) };
                let mut batch = Vec::new();
                let mut next = Some(ev);
                // Coalesce whatever is already queued into one network message.
                while let Some(ev) = next.take() {
                    match ev {
                        CaptureEvent::PermissionPending => {
                            inner.kvm.update(|i| i.message = Some(
                                "Answer the system dialog to allow input capture.".into()));
                            inner.kvm_changed();
                        }
                        CaptureEvent::Armed => {
                            inner.kvm.update(|i| { i.state = "armed".into(); i.message = None; });
                            inner.kvm_changed();
                        }
                        CaptureEvent::Failed(e) => return fail(e),
                        CaptureEvent::Activated { edge, x, y } => {
                            let fraction = local.fraction(edge, x, y);
                            let target = neighbors.iter().find(|(z, _)| z.edge == edge && z.contains(fraction)).copied();
                            match target.and_then(|(z, p)| links.get(&p).map(|l| (z, p, l))) {
                                Some((zone, peer, link)) => {
                                    let cursor = VirtualCursor::enter(link.desktop.clone(), edge.opposite(), zone.to_peer(fraction));
                                    let (cx, cy) = cursor.position();
                                    let _ = link.out.try_send(pb::Envelope::new(Body::InputEnter(pb::InputEnter { x: cx, y: cy })));
                                    chord.reset();
                                    active = Some(Active { peer, zone, cursor, last_ack: tokio::time::Instant::now() });
                                    inner.kvm.update(|i| { i.state = "controlling".into(); i.controlling = Some(peer.to_string()); });
                                    inner.kvm_changed();
                                }
                                None => {
                                    // Not ready: give the pointer straight back.
                                    let (rx, ry) = local.point_on_edge(edge, fraction);
                                    let _ = capture.cmd.send(CaptureCmd::Release { x: rx, y: ry }).await;
                                    if target.is_some() {
                                        inner.kvm.update(|i| i.message = Some(format!(
                                            "The device on the {} is not ready.", edge.name())));
                                        inner.kvm_changed();
                                    }
                                }
                            }
                        }
                        CaptureEvent::Dropped { edge, x, y, data } => {
                            let fraction = local.fraction(edge, x, y);
                            let target = neighbors
                                .iter()
                                .find(|(z, _)| z.edge == edge && z.contains(fraction))
                                .or_else(|| neighbors.iter().find(|(z, _)| z.edge == edge))
                                .map(|(_, p)| *p);
                            if let Some(peer) = target {
                                let link_out = links.get(&peer).map(|l| l.out.clone());
                                tokio::spawn(deliver_drop(inner.clone(), peer, data, link_out));
                            }
                        }
                        CaptureEvent::Deactivated => {
                            if let Some(a) = active.take() {
                                send_leave(&links, &a);
                                set_armed(&inner);
                            }
                        }
                        CaptureEvent::Input(ev) => {
                            if let Some(a) = active.as_mut() {
                                if chord.observe(&ev) {
                                    // Emergency release: return locally, at the edge.
                                    if let Some(a) = active.take() {
                                        send_leave(&links, &a);
                                        let (rx, ry) = local.point_on_edge(a.zone.edge, a.zone.from_peer(0.5));
                                        let _ = capture.cmd.send(CaptureCmd::Release { x: rx, y: ry }).await;
                                        set_armed(&inner);
                                    }
                                    batch.clear();
                                    break;
                                }
                                match ev {
                                    InputEvent::Motion { dx, dy, .. } => match a.cursor.apply(dx * tune.speed, dy * tune.speed) {
                                        Step::Moved { x, y } => {
                                            let (dx, dy) = tune.motion(dx, dy);
                                            batch.push(InputEvent::Motion { dx, dy, x, y });
                                        }
                                        Step::Leave { fraction } => {
                                            flush(&inner, &links, a, &mut batch);
                                            if let Some(a) = active.take() {
                                                send_leave(&links, &a);
                                                let (rx, ry) = local.point_on_edge(a.zone.edge, a.zone.from_peer(fraction));
                                                let _ = capture.cmd.send(CaptureCmd::Release { x: rx, y: ry }).await;
                                                set_armed(&inner);
                                            }
                                            break;
                                        }
                                    },
                                    other => batch.push(tune.scroll(other)),
                                }
                            }
                        }
                    }
                    if batch.len() < 256 {
                        next = capture.events.try_recv().ok();
                    }
                }
                if let Some(a) = active.as_mut() {
                    flush(&inner, &links, a, &mut batch);
                }
            }
            msg = link_rx.recv() => match msg {
                Some(LinkMsg::Up(peer, link)) => {
                    tracing::info!(peer = %peer.short(), "input link ready");
                    inner.kvm.set_problem(peer, None);
                    inner.kvm.peer_displays.lock().unwrap_or_else(|e| e.into_inner()).insert(peer, link.desktop.monitors.clone());
                    links.insert(peer, link);
                    inner.kvm_changed();
                }
                Some(LinkMsg::Down(peer, why)) => {
                    links.remove(&peer);
                    inner.kvm.set_problem(peer, Some(why));
                    if active.as_ref().is_some_and(|a| a.peer == peer)
                        && let Some(a) = active.take() {
                            let (rx, ry) = local.point_on_edge(a.zone.edge, a.zone.from_peer(0.5));
                            let _ = capture.cmd.send(CaptureCmd::Release { x: rx, y: ry }).await;
                            set_armed(&inner);
                        }
                    inner.kvm_changed();
                }
                Some(LinkMsg::Body(Body::InputAck(ack))) => {
                    let rtt = inner.now_us().saturating_sub(ack.sent_us) as f64 / 1000.0;
                    inner.kvm.record_rtt(rtt);
                }
                Some(LinkMsg::Body(_)) => {}
                None => return fail("input links stopped".into()),
            },
            _ = keepalive.tick() => {
                if let Some(a) = &active
                    && let Some(l) = links.get(&a.peer) {
                        let _ = l.out.try_send(pb::Envelope::new(Body::InputKeepalive(pb::InputKeepalive {})));
                    }
            }
        }
    }
}

fn set_armed(inner: &Inner) {
    inner.kvm.update(|i| {
        i.state = "armed".into();
        i.controlling = None;
    });
    inner.kvm_changed();
}

fn send_leave(links: &HashMap<DeviceId, Link>, a: &Active) {
    if let Some(l) = links.get(&a.peer) {
        let _ = l
            .out
            .try_send(pb::Envelope::new(Body::InputLeave(pb::InputLeave {})));
    }
}

fn flush(
    inner: &Inner,
    links: &HashMap<DeviceId, Link>,
    a: &mut Active,
    batch: &mut Vec<InputEvent>,
) {
    if batch.is_empty() {
        return;
    }
    let Some(l) = links.get(&a.peer) else {
        batch.clear();
        return;
    };
    let now = tokio::time::Instant::now();
    let want_ack = now.duration_since(a.last_ack) >= ACK_EVERY;
    if want_ack {
        a.last_ack = now;
    }
    let env = pb::Envelope::new(Body::InputBatch(pb::InputBatch {
        events: batch.iter().map(event_to_pb).collect(),
        sent_us: inner.now_us(),
        want_ack,
    }));
    if l.out.try_send(env).is_err() {
        tracing::debug!("input link congested; batch dropped");
    }
    batch.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip_through_protobuf() {
        let evs = [
            InputEvent::Motion {
                dx: 1.5,
                dy: -2.0,
                x: 10.0,
                y: 20.0,
            },
            InputEvent::Button {
                code: 0x110,
                pressed: true,
            },
            InputEvent::Scroll {
                dx: 0.0,
                dy: 15.0,
                discrete_x: 0,
                discrete_y: 1,
            },
            InputEvent::Key {
                usage: 0x04,
                pressed: false,
            },
        ];
        for ev in evs {
            assert_eq!(event_from_pb(&event_to_pb(&ev)), Some(ev));
        }
        let nan = pb::InputEventMsg {
            kind: Some(pb::input_event_msg::Kind::Motion(pb::InputMotion {
                dx: f32::NAN,
                dy: 0.0,
                x: 0.0,
                y: 0.0,
            })),
        };
        assert_eq!(event_from_pb(&nan), None);
    }

    #[test]
    fn hostile_display_lists_are_bounded() {
        let many: Vec<_> = (0..100)
            .map(|i| pb::DisplayRect {
                x: i,
                y: 0,
                w: 10,
                h: 10,
            })
            .chain([pb::DisplayRect {
                x: 0,
                y: 0,
                w: -5,
                h: 10,
            }])
            .collect();
        assert_eq!(rects_from_pb(&many).monitors.len(), 32);
    }
}
