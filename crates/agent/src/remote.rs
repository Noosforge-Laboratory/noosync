//! Remote desktop.
//!
//! *Host side* (another device views or controls this screen): accepted
//! only from a device holding `SCREEN`; control additionally needs `REMOTE`
//! and the shared input injector (one remote controller at a time, KVM
//! included). By default the local user is asked before every session, and
//! every session is visible in the app with a one-click disconnect.
//!
//! The host captures the latest frame, encodes it on a dedicated thread and
//! writes it to the session stream. The encoder only takes a new frame once
//! the previous packet has been handed to the network writer, so a slow link
//! drops frames instead of building a queue (latency stays bounded).
//!
//! *Viewer side*: the desktop app (or CLI) attaches a dedicated local
//! connection; the agent opens the QUIC stream to the host and relays
//! envelopes both ways, passing only the messages a viewer may send.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noosync_identity::DeviceId;
use noosync_input::InputEvent;
use noosync_input::event::PressedTracker;
use noosync_ipc::{AttachRequest, Event, LocalIo, RemoteInfo, RemotePrompt, RemoteSessionInfo};
use noosync_network::{RecvStream, SendStream};
use noosync_permissions::Capability;
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use noosync_screen::source::SourceStatus;
use noosync_screen::{EncodeSettings, Frame, Packet, ScreenPlatform, ScreenSettings, VideoEncoder};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{AgentError, Inner};

/// Time the host's OS may spend on its screen-capture permission dialog.
const CAPTURE_START_TIMEOUT: Duration = Duration::from_secs(180);
/// Time to reach the host and get its answer (includes the user prompt and
/// the host's OS permission dialog).
const OPEN_TIMEOUT: Duration = Duration::from_secs(300);
const STATS_EVERY: Duration = Duration::from_secs(1);
const LATENCY_WINDOW: usize = 120;

pub(crate) struct RemoteState {
    screen: Arc<dyn ScreenPlatform>,
    host_busy: tokio::sync::Mutex<()>,
    hosting: Mutex<HashMap<DeviceId, Session>>,
    viewing: Mutex<HashMap<DeviceId, Session>>,
    prompts: Mutex<HashMap<String, Prompt>>,
    message: Mutex<Option<String>>,
}

struct Session {
    control: bool,
    since: Instant,
    stop: watch::Sender<bool>,
}

struct Prompt {
    device: DeviceId,
    control: bool,
    deadline: Instant,
    reply: oneshot::Sender<bool>,
}

impl RemoteState {
    pub fn new(screen: Arc<dyn ScreenPlatform>) -> Self {
        Self {
            screen,
            host_busy: tokio::sync::Mutex::new(()),
            hosting: Mutex::default(),
            viewing: Mutex::default(),
            prompts: Mutex::default(),
            message: Mutex::default(),
        }
    }

    fn set_message(&self, m: Option<String>) {
        *self.message.lock().unwrap_or_else(|e| e.into_inner()) = m;
    }

    /// Answer a pending prompt. Returns false if it does not exist (any more).
    pub fn decide(&self, request_id: &str, accept: bool) -> bool {
        let p = self
            .prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
        p.is_some_and(|p| p.reply.send(accept).is_ok())
    }

    /// End the sessions with `peer` (both directions). Returns true if any.
    pub fn disconnect(&self, peer: DeviceId) -> bool {
        let mut any = false;
        for map in [&self.hosting, &self.viewing] {
            if let Some(s) = map.lock().unwrap_or_else(|e| e.into_inner()).get(&peer) {
                let _ = s.stop.send(true);
                any = true;
            }
        }
        any
    }

    /// Permissions of `peer` changed: end a hosted session it may no longer have.
    pub fn permissions_changed(&self, peer: DeviceId, screen: bool, remote: bool) {
        if let Some(s) = self
            .hosting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&peer)
            && (!screen || (s.control && !remote))
        {
            let _ = s.stop.send(true);
        }
    }
}

impl Inner {
    pub fn remote_info(&self) -> RemoteInfo {
        let cfg = self.cfg().remote;
        let name = |id: DeviceId| {
            self.trust
                .get(id)
                .ok()
                .flatten()
                .map_or_else(|| id.short(), |d| d.name)
        };
        let list = |m: &Mutex<HashMap<DeviceId, Session>>| {
            m.lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(id, s)| RemoteSessionInfo {
                    device_id: id.to_string(),
                    name: name(*id),
                    control: s.control,
                    since_secs: s.since.elapsed().as_secs(),
                })
                .collect::<Vec<_>>()
        };
        let pending = self
            .remote
            .prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(rid, p)| prompt_info(rid, p, name(p.device)))
            .collect();
        let backend = self.remote.screen.name();
        RemoteInfo {
            backend: backend.into(),
            supported: backend != "unsupported",
            ask: cfg.ask,
            max_fps: cfg.max_fps,
            bitrate_kbps: cfg.bitrate_kbps,
            hosting: list(&self.remote.hosting),
            viewing: list(&self.remote.viewing),
            pending,
            message: self
                .remote
                .message
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    pub fn remote_changed(&self) {
        self.emit(Event::RemoteChanged(self.remote_info()));
    }

    fn authorized(&self, peer: DeviceId, cap: Capability) -> bool {
        self.trust.authorize(peer, cap).is_ok_and(|r| r.is_ok())
    }
}

fn prompt_info(request_id: &str, p: &Prompt, name: String) -> RemotePrompt {
    RemotePrompt {
        request_id: request_id.to_string(),
        device_id: p.device.to_string(),
        name,
        control: p.control,
        expires_in_secs: p
            .deadline
            .saturating_duration_since(Instant::now())
            .as_secs(),
    }
}

async fn ask_user(inner: &Arc<Inner>, peer: DeviceId, control: bool, timeout: Duration) -> bool {
    let (tx, rx) = oneshot::channel();
    let rid = noosync_core::util::random_id().unwrap_or_else(|_| format!("{:p}", &tx));
    let prompt = Prompt {
        device: peer,
        control,
        deadline: Instant::now() + timeout,
        reply: tx,
    };
    let name = inner
        .trust
        .get(peer)
        .ok()
        .flatten()
        .map_or_else(|| peer.short(), |d| d.name);
    let info = prompt_info(&rid, &prompt, name);
    inner
        .remote
        .prompts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(rid.clone(), prompt);
    inner.emit(Event::RemoteRequested(info));
    inner.remote_changed();
    let answer = matches!(tokio::time::timeout(timeout, rx).await, Ok(Ok(true)));
    inner
        .remote
        .prompts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&rid);
    inner.remote_changed();
    answer
}

async fn refuse(send: &mut SendStream, code: pb::ErrorCode, msg: &str) -> Result<(), AgentError> {
    write_envelope(send, &pb::Envelope::error(code, msg)).await?;
    let _ = send.finish();
    Ok(())
}

// ================================================================ host side

/// Serve a `RemoteOpen` from a device holding the `SCREEN` permission.
pub async fn serve_remote(
    inner: Arc<Inner>,
    peer: DeviceId,
    mut send: SendStream,
    recv: RecvStream,
    open: pb::RemoteOpen,
) -> Result<(), AgentError> {
    let Ok(_busy) = inner.remote.host_busy.try_lock() else {
        return refuse(
            &mut send,
            pb::ErrorCode::RemoteBusy,
            "this screen is already being shared",
        )
        .await;
    };
    let cfg = inner.cfg().remote;
    let mut control = open.control;
    let mut note = String::new();
    if control && !inner.authorized(peer, Capability::Remote) {
        control = false;
        note = "view only: this device has not been allowed to control the host".into();
    }
    // The user's own devices are never asked about.
    let own = inner.trust.is_own(peer).unwrap_or(false);
    if cfg.ask
        && !own
        && !ask_user(
            &inner,
            peer,
            control,
            Duration::from_secs(cfg.ask_timeout_secs),
        )
        .await
    {
        let _ = inner.trust.audit(Some(peer), "remote_session", "declined");
        return refuse(
            &mut send,
            pb::ErrorCode::RemoteDeclined,
            "the user of the host declined (or did not answer)",
        )
        .await;
    }
    let fps = if open.max_fps == 0 {
        cfg.max_fps
    } else {
        open.max_fps.min(cfg.max_fps)
    };
    let kbps = if open.bitrate_kbps == 0 {
        cfg.bitrate_kbps
    } else {
        open.bitrate_kbps.min(cfg.bitrate_kbps)
    };

    // Screen capture (may show an OS permission dialog on the host).
    let screen = match start_capture(&inner, fps as f32).await {
        Ok(s) => s,
        Err(msg) => {
            inner.remote.set_message(Some(msg.clone()));
            inner.remote_changed();
            return refuse(&mut send, pb::ErrorCode::ScreenUnavailable, &msg).await;
        }
    };
    inner.remote.set_message(None);

    // Control uses the shared injector (one remote controller at a time).
    let mut injector = None;
    if control {
        match crate::kvm::acquire_injector(&inner).await {
            Ok(g) => injector = Some(g),
            Err((_, msg)) => {
                control = false;
                note = format!("view only: {msg}");
            }
        }
    }

    let first = screen.frames.borrow().clone();
    let mut desktop = inner.kvm.displays();
    let desktop_origin = desktop
        .monitors
        .iter()
        .fold(None, |acc: Option<(i32, i32)>, m| {
            Some(acc.map_or((m.x, m.y), |(x, y)| (x.min(m.x), y.min(m.y))))
        })
        .map_or((0.0, 0.0), |(x, y)| (x as f32, y as f32));
    // A source that knows which monitors it shows (the Linux portal) says so.
    let shown = screen.monitors();
    if !shown.is_empty() {
        desktop.monitors = shown
            .iter()
            .map(|&[x, y, w, h]| noosync_input::Rect { x, y, w, h })
            .collect();
    }
    if desktop.monitors.is_empty()
        && let Some(f) = &first
    {
        desktop.monitors.push(noosync_input::Rect {
            x: 0,
            y: 0,
            w: i32::try_from(f.width).unwrap_or(i32::MAX),
            h: i32::try_from(f.height).unwrap_or(i32::MAX),
        });
    }
    write_envelope(
        &mut send,
        &pb::Envelope::new(Body::RemoteAccept(pb::RemoteAccept {
            displays: crate::kvm::rects_to_pb(&desktop),
            control,
            codec: "h264".into(),
            note,
        })),
    )
    .await?;

    let (stop_tx, mut stop_rx) = watch::channel(false);
    inner
        .remote
        .hosting
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            peer,
            Session {
                control,
                since: Instant::now(),
                stop: stop_tx,
            },
        );
    inner.remote_changed();
    let _ = inner.trust.audit(
        Some(peer),
        "remote_session",
        if control {
            "started (control)"
        } else {
            "started (view)"
        },
    );
    tracing::info!(peer = %peer.short(), control, fps, kbps, "remote session started");

    let shared = Arc::new(EncShared {
        keyframe: AtomicBool::new(true),
        fps: AtomicU32::new(fps),
        kbps: AtomicU32::new(kbps),
        max_fps: cfg.max_fps,
        max_kbps: cfg.bitrate_kbps,
        encode_us: AtomicU64::new(0),
        stop: AtomicBool::new(false),
        latency: Mutex::default(),
    });
    let (pkt_tx, pkt_rx) = mpsc::channel::<Packet>(1);
    let enc_thread = {
        let shared = shared.clone();
        let frames = screen.frames.clone();
        let rt = tokio::runtime::Handle::current();
        let keyframe_secs = cfg.keyframe_secs;
        std::thread::Builder::new()
            .name("noosync-encoder".into())
            .spawn(move || encoder_thread(&rt, frames, &shared, &pkt_tx, keyframe_secs))
            .map_err(|e| AgentError::Invalid(format!("encoder thread: {e}")))?
    };
    let writer = tokio::spawn(video_writer(inner.clone(), send, pkt_rx, shared.clone()));

    // Control loop: viewer messages (input, acks, quality, key frames).
    let (in_tx, mut in_rx) = mpsc::channel::<Body>(256);
    let reader = tokio::spawn(async move {
        let mut recv = recv;
        while let Ok(env) = read_envelope(&mut recv).await {
            if let Some(b) = env.body
                && in_tx.send(b).await.is_err()
            {
                break;
            }
        }
    });
    let mut tracker = PressedTracker::default();
    let mut homed = false;
    let mut writer = writer;
    let reason = loop {
        let body = tokio::select! {
            b = in_rx.recv() => match b {
                Some(b) => b,
                None => break "viewer closed the session",
            },
            _ = stop_rx.changed() => break "ended on the host",
            _ = &mut writer => break "video stream closed",
        };
        match body {
            Body::InputBatch(batch) => {
                let Some(inj) = injector.as_ref().and_then(|g| g.as_ref()) else {
                    continue;
                };
                // Backends use x/y when they can position absolutely and
                // the deltas otherwise.
                let events: Vec<InputEvent> = batch
                    .events
                    .iter()
                    .take(4096)
                    .filter_map(crate::kvm::event_from_pb)
                    .collect();
                for ev in &events {
                    tracker.observe(ev);
                }
                // A backend that only moves by deltas (Linux portal) first
                // pushes the pointer into the desktop's top-left corner, then
                // moves it to the viewer's pointer: from there on the viewer's
                // deltas keep both in step.
                if !inj.absolute()
                    && !homed
                    && let Some(i) = events
                        .iter()
                        .position(|e| matches!(e, InputEvent::Motion { .. }))
                    && let InputEvent::Motion { x, y, .. } = events[i]
                {
                    homed = true;
                    let (ox, oy) = desktop_origin;
                    let mut events = events;
                    let after = events.split_off(i + 1);
                    events.pop();
                    let steps = [
                        events,
                        vec![InputEvent::Motion {
                            dx: -100_000.0,
                            dy: -100_000.0,
                            x: 0.0,
                            y: 0.0,
                        }],
                        vec![InputEvent::Motion {
                            dx: x - ox,
                            dy: y - oy,
                            x,
                            y,
                        }],
                        after,
                    ];
                    let mut ok = true;
                    for step in steps.into_iter().filter(|s| !s.is_empty()) {
                        ok = ok && inj.send(step).await;
                    }
                    if !ok {
                        break "input injection stopped";
                    }
                    continue;
                }
                if !inj.send(events).await {
                    break "input injection stopped";
                }
            }
            Body::RemoteAck(a) => {
                let now = inner.now_us();
                if a.capture_us > 0 && now >= a.capture_us {
                    shared.record_latency((now - a.capture_us) as f64 / 1000.0);
                }
            }
            Body::RemoteKeyframe(_) => shared.keyframe.store(true, Ordering::Relaxed),
            Body::RemoteQuality(q) => {
                if q.max_fps > 0 {
                    shared
                        .fps
                        .store(q.max_fps.min(shared.max_fps), Ordering::Relaxed);
                }
                if q.bitrate_kbps > 0 {
                    shared.kbps.store(
                        q.bitrate_kbps.clamp(100, shared.max_kbps),
                        Ordering::Relaxed,
                    );
                }
            }
            Body::RemoteEnd(_) => break "viewer ended the session",
            _ => {}
        }
    };
    if let Some(inj) = injector.as_ref().and_then(|g| g.as_ref()) {
        crate::kvm::release(inj, &mut tracker).await;
    }
    drop(injector);
    shared.stop.store(true, Ordering::Relaxed);
    drop(screen);
    reader.abort();
    writer.abort();
    let _ = tokio::task::spawn_blocking(move || enc_thread.join()).await;
    inner
        .remote
        .hosting
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&peer);
    inner.remote_changed();
    let _ = inner
        .trust
        .audit(Some(peer), "remote_session", &format!("ended: {reason}"));
    tracing::info!(peer = %peer.short(), reason, "remote session ended");
    Ok(())
}

async fn start_capture(
    inner: &Arc<Inner>,
    fps: f32,
) -> Result<noosync_screen::ScreenHandle, String> {
    let mut h = inner
        .remote
        .screen
        .start(ScreenSettings {
            max_fps: fps,
            monitor: None,
        })
        .map_err(|e| e.to_string())?;
    let deadline = tokio::time::Instant::now() + CAPTURE_START_TIMEOUT;
    loop {
        if h.frames.borrow().is_some() {
            return Ok(h);
        }
        let status = h.status.borrow().clone();
        match status {
            SourceStatus::Failed(e) => return Err(format!("screen capture failed: {e}")),
            SourceStatus::PermissionPending => {
                inner.remote.set_message(Some(
                    "A device wants to see this screen: answer the system's \
                     screen sharing dialog."
                        .into(),
                ));
                inner.remote_changed();
            }
            SourceStatus::Starting | SourceStatus::Running => {}
        }
        tokio::select! {
            r = tokio::time::timeout_at(deadline, h.frames.changed()) => match r {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err("screen capture stopped".into()),
                Err(_) => return Err("the screen sharing dialog was not answered".into()),
            },
            r = h.status.changed() => if r.is_err() {
                return Err("screen capture stopped".into());
            },
        }
    }
}

struct EncShared {
    keyframe: AtomicBool,
    fps: AtomicU32,
    kbps: AtomicU32,
    max_fps: u32,
    max_kbps: u32,
    /// Moving average of convert+encode time.
    encode_us: AtomicU64,
    stop: AtomicBool,
    /// Capture -> viewer decoded -> ack received, in ms.
    latency: Mutex<VecDeque<f64>>,
}

impl EncShared {
    fn record_latency(&self, ms: f64) {
        let mut l = self.latency.lock().unwrap_or_else(|e| e.into_inner());
        if l.len() == LATENCY_WINDOW {
            l.pop_front();
        }
        l.push_back(ms);
    }
    fn latency_p50(&self) -> f32 {
        let mut v: Vec<f64> = self
            .latency
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        if v.is_empty() {
            return 0.0;
        }
        v.sort_by(f64::total_cmp);
        v[v.len() / 2] as f32
    }
}

/// Capture -> encode loop on its own thread (encoding is CPU-bound).
fn encoder_thread(
    rt: &tokio::runtime::Handle,
    mut frames: watch::Receiver<Option<Frame>>,
    shared: &EncShared,
    out: &mpsc::Sender<Packet>,
    keyframe_secs: u32,
) {
    let mut enc: Option<VideoEncoder> = None;
    let mut last = Instant::now() - Duration::from_secs(1);
    // The frame already captured goes out first: a source that only sends
    // frames on change (the Linux portal on an idle screen) may not send
    // another for a long time.
    frames.mark_changed();
    while !shared.stop.load(Ordering::Relaxed) {
        // Wait until the writer can take a packet, then for a new frame.
        let Ok(permit) = rt.block_on(out.reserve()) else {
            break;
        };
        let changed = rt.block_on(async {
            tokio::time::timeout(Duration::from_millis(500), frames.changed()).await
        });
        match changed {
            Ok(Ok(())) => {}
            Ok(Err(_)) => break,
            Err(_) => {
                drop(permit);
                continue;
            }
        }
        let fps = shared.fps.load(Ordering::Relaxed).max(1);
        let gap = Duration::from_secs_f64(1.0 / f64::from(fps));
        let since = last.elapsed();
        if since < gap {
            std::thread::sleep(gap - since);
        }
        let Some(frame) = frames.borrow_and_update().clone() else {
            continue;
        };
        let kbps = shared.kbps.load(Ordering::Relaxed);
        let rebuild = enc.as_ref().is_none_or(|e| {
            e.dimensions() != (frame.width & !1, frame.height & !1)
                || e.settings().bitrate_bps != kbps * 1000
                || e.settings().max_fps != fps as f32
        });
        if rebuild {
            match VideoEncoder::new(
                frame.width,
                frame.height,
                EncodeSettings {
                    bitrate_bps: kbps * 1000,
                    max_fps: fps as f32,
                    keyframe_secs,
                },
            ) {
                Ok(e) => enc = Some(e),
                Err(e) => {
                    tracing::warn!(error = %e, "cannot create video encoder");
                    break;
                }
            }
        }
        let Some(e) = enc.as_mut() else { break };
        if shared.keyframe.swap(false, Ordering::Relaxed) {
            e.request_keyframe();
        }
        let t = Instant::now();
        last = t;
        match e.encode(&frame) {
            Ok(Some(p)) => {
                let us = u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
                let avg = shared.encode_us.load(Ordering::Relaxed);
                shared.encode_us.store(
                    if avg == 0 { us } else { (avg * 7 + us) / 8 },
                    Ordering::Relaxed,
                );
                permit.send(p);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(error = %err, "video encoding failed");
                enc = None;
            }
        }
    }
}

async fn video_writer(
    inner: Arc<Inner>,
    mut send: SendStream,
    mut packets: mpsc::Receiver<Packet>,
    shared: Arc<EncShared>,
) {
    let mut tick = tokio::time::interval(STATS_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (mut frames, mut bytes, mut window) = (0u32, 0u64, Instant::now());
    loop {
        let env = tokio::select! {
            p = packets.recv() => {
                let Some(p) = p else { break };
                frames += 1;
                bytes += p.data.len() as u64;
                let capture_us = u64::try_from(
                    p.captured.saturating_duration_since(inner.started).as_micros(),
                )
                .unwrap_or(0);
                pb::Envelope::new(Body::VideoFrame(pb::VideoFrame {
                    data: p.data,
                    keyframe: p.keyframe,
                    seq: p.seq,
                    capture_us,
                    width: p.width,
                    height: p.height,
                }))
            }
            _ = tick.tick() => {
                let secs = window.elapsed().as_secs_f32().max(0.001);
                let stats = pb::RemoteStats {
                    fps: frames as f32 / secs,
                    kbps: bytes as f32 * 8.0 / 1000.0 / secs,
                    latency_ms: shared.latency_p50(),
                    encode_ms: shared.encode_us.load(Ordering::Relaxed) as f32 / 1000.0,
                };
                (frames, bytes, window) = (0, 0, Instant::now());
                pb::Envelope::new(Body::RemoteStats(stats))
            }
        };
        if write_envelope(&mut send, &env).await.is_err() {
            break;
        }
    }
    let _ = send.finish();
}

// ============================================================== viewer side

/// Serve an attached local connection.
pub async fn attach(inner: Arc<Inner>, request: AttachRequest, io: LocalIo) {
    match request {
        AttachRequest::RemoteView {
            device_id,
            control,
            max_fps,
            bitrate_kbps,
        } => view(inner, &device_id, control, max_fps, bitrate_kbps, io).await,
    }
}

/// Messages the local viewer may send to the host.
fn viewer_may_send(b: &Body) -> bool {
    matches!(
        b,
        Body::InputBatch(_)
            | Body::RemoteAck(_)
            | Body::RemoteKeyframe(_)
            | Body::RemoteQuality(_)
            | Body::RemoteEnd(_)
    )
}

async fn view(
    inner: Arc<Inner>,
    device_id: &str,
    control: bool,
    max_fps: Option<u32>,
    bitrate_kbps: Option<u32>,
    io: LocalIo,
) {
    let LocalIo {
        mut reader,
        mut writer,
    } = io;
    let fail = |code: pb::ErrorCode, msg: String| pb::Envelope::error(code, msg);
    let Ok(peer) = device_id.parse::<DeviceId>() else {
        let _ = write_envelope(
            &mut writer,
            &fail(pb::ErrorCode::BadRequest, "invalid device id".into()),
        )
        .await;
        return;
    };
    if !inner.trust.get(peer).is_ok_and(|d| d.is_some()) {
        let _ = write_envelope(
            &mut writer,
            &fail(pb::ErrorCode::Unauthorized, "device is not paired".into()),
        )
        .await;
        return;
    }
    let opened = tokio::time::timeout(OPEN_TIMEOUT, async {
        let conn = crate::connections::connect_to(&inner, peer).await?;
        let (mut send, recv) = conn.open_bi().await?;
        write_envelope(
            &mut send,
            &pb::Envelope::new(Body::RemoteOpen(pb::RemoteOpen {
                control,
                max_fps: max_fps.unwrap_or(0),
                bitrate_kbps: bitrate_kbps.unwrap_or(0),
            })),
        )
        .await?;
        Ok::<_, AgentError>((send, recv))
    })
    .await;
    let (mut send, mut recv) = match opened {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            let _ =
                write_envelope(&mut writer, &fail(pb::ErrorCode::Internal, e.to_string())).await;
            return;
        }
        Err(_) => {
            let _ = write_envelope(
                &mut writer,
                &fail(pb::ErrorCode::Internal, "timed out".into()),
            )
            .await;
            return;
        }
    };

    let (stop_tx, mut stop_rx) = watch::channel(false);
    let mut registered = false;
    let down = async {
        // Host -> viewer. Registers the session when the host accepts.
        while let Ok(env) = read_envelope(&mut recv).await {
            if let Some(Body::RemoteAccept(a)) = &env.body
                && !registered
            {
                registered = true;
                inner
                    .remote
                    .viewing
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        peer,
                        Session {
                            control: a.control,
                            since: Instant::now(),
                            stop: stop_tx.clone(),
                        },
                    );
                inner.remote_changed();
            }
            if write_envelope(&mut writer, &env).await.is_err() {
                break;
            }
        }
    };
    let up = async {
        while let Ok(env) = read_envelope(&mut reader).await {
            let Some(body) = env.body.as_ref() else {
                continue;
            };
            if !viewer_may_send(body) {
                continue;
            }
            if write_envelope(&mut send, &env).await.is_err() {
                break;
            }
        }
        let _ = write_envelope(
            &mut send,
            &pb::Envelope::new(Body::RemoteEnd(pb::RemoteEnd {
                reason: "viewer closed".into(),
            })),
        )
        .await;
        let _ = send.finish();
    };
    tokio::select! {
        () = down => {}
        () = up => {}
        _ = stop_rx.changed() => {}
    }
    let removed = inner
        .remote
        .viewing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&peer)
        .is_some();
    if removed {
        inner.remote_changed();
    }
}
