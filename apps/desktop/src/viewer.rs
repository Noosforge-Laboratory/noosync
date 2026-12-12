//! Remote desktop viewer windows.
//!
//! Each viewer owns a dedicated local connection to the agent (attached
//! session) on its own thread: one task reads envelopes and decodes H.264,
//! publishing only the newest picture for the window; another writes input
//! and acknowledgements. The window scales the picture to fit and, when the
//! host granted control, turns pointer and keyboard events over the picture
//! into input events in the host's desktop coordinates.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui::{self, RichText};
use noosync_core::Paths;
use noosync_ipc::{AttachRequest, Client};
use noosync_protocol::pb::{self, envelope::Body, input_event_msg::Kind};
use noosync_protocol::{read_envelope, write_envelope};
use noosync_screen::VideoDecoder;
use tokio::sync::mpsc;

use crate::theme;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;
const HID_LCTRL: u32 = 0xE0;
const HID_LSHIFT: u32 = 0xE1;
const HID_LALT: u32 = 0xE2;

struct Accepted {
    control: bool,
    note: String,
    /// Host desktop bounds the picture covers: x, y, w, h.
    bounds: (f32, f32, f32, f32),
    /// The host's monitors inside those bounds.
    displays: Vec<(f32, f32, f32, f32)>,
}

#[derive(Default)]
struct Shared {
    status: String,
    accepted: Option<Accepted>,
    image: Option<egui::ColorImage>,
    stats: Option<pb::RemoteStats>,
    decode_ms: f32,
    recv_fps: f32,
    ended: Option<String>,
}

enum Up {
    Input(Vec<pb::InputEventMsg>),
    End,
}

pub struct Viewer {
    pub device_id: String,
    pub name: String,
    viewport: egui::ViewportId,
    shared: Arc<Mutex<Shared>>,
    up: mpsc::Sender<Up>,
    texture: Option<egui::TextureHandle>,
    /// Send this window's keyboard and mouse to the host.
    pub send_input: bool,
    mods: egui::Modifiers,
    keys_down: HashSet<u32>,
    buttons_down: HashSet<u32>,
    last_pos: Option<(f32, f32)>,
    pub open: bool,
    /// Show one of the host's monitors (index) instead of all of them.
    focus: Option<usize>,
    fullscreen: bool,
    /// Files dropped on this window, to be sent to the device.
    pub dropped: Vec<std::path::PathBuf>,
}

fn lock(s: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

impl Viewer {
    pub fn spawn(
        ctx: &egui::Context,
        paths: Paths,
        device_id: String,
        name: String,
        control: bool,
    ) -> Self {
        let viewport = egui::ViewportId::from_hash_of(("remote", &device_id));
        let shared = Arc::new(Mutex::new(Shared {
            status: format!("Asking {name} to share its screen…"),
            ..Shared::default()
        }));
        let (up_tx, up_rx) = mpsc::channel(256);
        let sh = shared.clone();
        let ctx2 = ctx.clone();
        let id = device_id.clone();
        let spawned = std::thread::Builder::new()
            .name("noosync-viewer".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();
                match rt {
                    Ok(rt) => rt.block_on(session(
                        ctx2.clone(),
                        viewport,
                        paths,
                        id,
                        control,
                        sh.clone(),
                        up_rx,
                    )),
                    Err(e) => lock(&sh).ended = Some(format!("runtime error: {e}")),
                }
                ctx2.request_repaint_of(viewport);
            });
        if let Err(e) = spawned {
            lock(&shared).ended = Some(format!("cannot start viewer: {e}"));
        }
        Self {
            device_id,
            name,
            viewport,
            shared,
            up: up_tx,
            texture: None,
            send_input: control,
            mods: egui::Modifiers::default(),
            keys_down: HashSet::new(),
            buttons_down: HashSet::new(),
            last_pos: None,
            open: true,
            focus: None,
            fullscreen: false,
            dropped: Vec::new(),
        }
    }

    fn send(&self, events: Vec<pb::InputEventMsg>) {
        if !events.is_empty() {
            // Input is never queued without bound: drop if the link stalls.
            let _ = self.up.try_send(Up::Input(events));
        }
    }

    fn release_all(&mut self) -> Vec<pb::InputEventMsg> {
        let mut out: Vec<_> = self.keys_down.drain().map(|u| key(u, false)).collect();
        out.extend(self.buttons_down.drain().map(|c| button(c, false)));
        self.mods = egui::Modifiers::default();
        out
    }

    /// Draw the window (call every frame of the main window).
    pub fn show(&mut self, ctx: &egui::Context) {
        let title = format!("{} — Noosync remote", self.name);
        let builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([1280.0, 760.0]);
        ctx.show_viewport_immediate(self.viewport, builder, |ui, _class| self.ui(ui));
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // Files dropped on the remote window go to that device.
        let (hovering, dropped) = ctx.input(|i| {
            (
                !i.raw.hovered_files.is_empty(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>(),
            )
        });
        self.dropped.extend(dropped);
        if hovering {
            egui::Area::new(egui::Id::unique("viewer-drop"))
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(format!("Drop to send to {}", self.name))
                                .size(18.0)
                                .strong(),
                        );
                    });
                });
        }
        // F11: full screen (the picture fills the monitor).
        if ctx.input(|i| i.key_pressed(egui::Key::F11)) {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            let rel = self.release_all();
            self.send(rel);
            let _ = self.up.try_send(Up::End);
            self.open = false;
            return;
        }
        let (status, ended, control, note, bounds, displays, stats, decode_ms, recv_fps, image) = {
            let mut s = lock(&self.shared);
            (
                s.status.clone(),
                s.ended.clone(),
                s.accepted.as_ref().is_some_and(|a| a.control),
                s.accepted
                    .as_ref()
                    .map(|a| a.note.clone())
                    .unwrap_or_default(),
                s.accepted.as_ref().map(|a| a.bounds),
                s.accepted
                    .as_ref()
                    .map(|a| a.displays.clone())
                    .unwrap_or_default(),
                s.stats,
                s.decode_ms,
                s.recv_fps,
                s.image.take(),
            )
        };
        if let Some(img) = image {
            match self.texture.as_mut() {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ctx.load_texture(
                        format!("remote-{}", self.device_id),
                        img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }

        egui::Panel::top("remote-bar")
            .frame(egui::Frame::new().fill(theme::sidebar_fill(ui)).inner_margin(egui::Margin::symmetric(10, 6)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&self.name).strong());
                    if let Some(e) = &ended {
                        ui.label(RichText::new(e).color(theme::ERR));
                    } else if bounds.is_none() {
                        ui.label(RichText::new(&status).weak());
                    } else if let Some(st) = &stats {
                        ui.label(
                            RichText::new(format!(
                                "{:.0} fps · {:.1} Mbit/s · encode {:.1} ms · decode {:.1} ms · latency {:.0} ms",
                                recv_fps,
                                st.kbps / 1000.0,
                                st.encode_ms,
                                decode_ms,
                                st.latency_ms
                            ))
                            .weak()
                            .monospace(),
                        )
                        .on_hover_text(
                            "Latency: host capture → decoded here → acknowledgement back at the host \
                             (includes one network round trip).",
                        );
                    }
                    if !note.is_empty() {
                        ui.label(RichText::new(&note).small().color(theme::WARN));
                    }
                    // Several monitors: show all, or zoom to one.
                    if displays.len() > 1 {
                        ui.separator();
                        if ui.selectable_label(self.focus.is_none(), "All screens").clicked() {
                            self.focus = None;
                        }
                        for i in 0..displays.len() {
                            if ui
                                .selectable_label(self.focus == Some(i), format!("Screen {}", i + 1))
                                .clicked()
                            {
                                self.focus = Some(i);
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(if self.fullscreen { "Exit full screen" } else { "Full screen" })
                            .on_hover_text("F11")
                            .clicked()
                        {
                            self.fullscreen = !self.fullscreen;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
                        }
                        if ui.button("Disconnect").clicked() {
                            let rel = self.release_all();
                            self.send(rel);
                            let _ = self.up.try_send(Up::End);
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if control {
                            let before = self.send_input;
                            ui.checkbox(&mut self.send_input, "Send mouse & keyboard")
                                .on_hover_text("Off: watch only. System shortcuts such as Alt+Tab stay on this computer.");
                            if before && !self.send_input {
                                let rel = self.release_all();
                                self.send(rel);
                            }
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(egui::Color32::BLACK))
            .show(ui, |ui| {
                let avail = ui.available_rect_before_wrap();
                let Some(tex) = &self.texture else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(ended.as_deref().unwrap_or(&status))
                                .color(egui::Color32::GRAY),
                        );
                    });
                    return;
                };
                let [tw, th] = tex.resolution();
                // The part of the host desktop to show: all, or one monitor.
                let view = match (bounds, self.focus.and_then(|i| displays.get(i))) {
                    (Some(b), Some(&d)) => Some((b, d)),
                    (Some(b), None) => Some((b, b)),
                    _ => None,
                };
                let uv = view.map_or(
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    |(b, v)| crop_uv(b, v),
                );
                let (cw, ch) = (tw as f32 * uv.width(), th as f32 * uv.height());
                let scale = (avail.width() / cw).min(avail.height() / ch);
                let size = egui::vec2(cw * scale, ch * scale);
                let rect = egui::Rect::from_center_size(avail.center(), size);
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                ui.painter().image(tex.id(), rect, uv, egui::Color32::WHITE);
                if control && self.send_input && ended.is_none() {
                    if let Some((_, v)) = view {
                        let out = self.collect_input(&ctx, rect, v);
                        self.send(out);
                    }
                    if resp.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                    }
                }
            });
    }

    /// Translate this frame's window events into host input events.
    fn collect_input(
        &mut self,
        ctx: &egui::Context,
        rect: egui::Rect,
        (bx, by, bw, bh): (f32, f32, f32, f32),
    ) -> Vec<pb::InputEventMsg> {
        let (events, mods, focused) = ctx.input(|i| (i.events.clone(), i.modifiers, i.focused));
        if !focused {
            return self.release_all();
        }
        let mut out = Vec::new();
        let to_host = |p: egui::Pos2| {
            let fx = ((p.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
            let fy = ((p.y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
            (bx + fx * (bw - 1.0), by + fy * (bh - 1.0))
        };
        // Modifiers arrive as state, not as key events.
        for (was, now, usage) in [
            (self.mods.ctrl, mods.ctrl, HID_LCTRL),
            (self.mods.shift, mods.shift, HID_LSHIFT),
            (self.mods.alt, mods.alt, HID_LALT),
        ] {
            if was != now {
                self.track_key(usage, now, &mut out);
            }
        }
        self.mods = mods;
        let mut motion = None;
        for ev in events {
            match ev {
                egui::Event::PointerMoved(p) if rect.contains(p) => motion = Some(to_host(p)),
                egui::Event::PointerButton {
                    pos,
                    button: b,
                    pressed,
                    ..
                } => {
                    let code = match b {
                        egui::PointerButton::Primary => BTN_LEFT,
                        egui::PointerButton::Secondary => BTN_RIGHT,
                        egui::PointerButton::Middle => BTN_MIDDLE,
                        egui::PointerButton::Extra1 => BTN_SIDE,
                        egui::PointerButton::Extra2 => BTN_EXTRA,
                    };
                    // Presses only over the picture; releases always (no stuck buttons).
                    if pressed && !rect.contains(pos) {
                        continue;
                    }
                    if !pressed && !self.buttons_down.contains(&code) {
                        continue;
                    }
                    if let Some(m) = motion.take() {
                        out.push(self.motion(m));
                    }
                    out.push(self.motion(to_host(pos)));
                    if pressed {
                        self.buttons_down.insert(code);
                    } else {
                        self.buttons_down.remove(&code);
                    }
                    out.push(button(code, pressed));
                }
                egui::Event::MouseWheel { unit, delta, .. } => {
                    let (dx, dy, cx, cy) = match unit {
                        egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => {
                            (0.0, 0.0, -delta.x.round() as i32, -delta.y.round() as i32)
                        }
                        egui::MouseWheelUnit::Point => (-delta.x, -delta.y, 0, 0),
                    };
                    out.push(pb::InputEventMsg {
                        kind: Some(Kind::Scroll(pb::InputScroll {
                            dx,
                            dy,
                            discrete_x: cx,
                            discrete_y: cy,
                        })),
                    });
                }
                egui::Event::Key {
                    key: k,
                    physical_key,
                    pressed,
                    ..
                } => {
                    // F11 is this window's full-screen key.
                    if k == egui::Key::F11 {
                        continue;
                    }
                    if let Some(u) = hid_from_key(physical_key.unwrap_or(k)) {
                        self.track_key(u, pressed, &mut out);
                    }
                }
                // egui turns Ctrl+C/X/V into these and swallows the key press.
                egui::Event::Copy => self.tap(0x06, &mut out),
                egui::Event::Cut => self.tap(0x1B, &mut out),
                egui::Event::Paste(_) => self.tap(0x19, &mut out),
                _ => {}
            }
        }
        if let Some(m) = motion {
            out.push(self.motion(m));
        }
        out
    }

    fn motion(&mut self, (x, y): (f32, f32)) -> pb::InputEventMsg {
        let (dx, dy) = self
            .last_pos
            .map_or((0.0, 0.0), |(px, py)| (x - px, y - py));
        self.last_pos = Some((x, y));
        pb::InputEventMsg {
            kind: Some(Kind::Motion(pb::InputMotion { dx, dy, x, y })),
        }
    }

    fn track_key(&mut self, usage: u32, pressed: bool, out: &mut Vec<pb::InputEventMsg>) {
        if pressed {
            self.keys_down.insert(usage);
        } else if !self.keys_down.remove(&usage) {
            return;
        }
        out.push(key(usage, pressed));
    }

    fn tap(&mut self, usage: u32, out: &mut Vec<pb::InputEventMsg>) {
        out.push(key(usage, true));
        out.push(key(usage, false));
    }
}

fn key(usage: u32, pressed: bool) -> pb::InputEventMsg {
    pb::InputEventMsg {
        kind: Some(Kind::Key(pb::InputKey { usage, pressed })),
    }
}

fn button(code: u32, pressed: bool) -> pb::InputEventMsg {
    pb::InputEventMsg {
        kind: Some(Kind::Button(pb::InputButton { code, pressed })),
    }
}

/// egui key (physical position when known) -> USB HID usage (page 7).
fn hid_from_key(k: egui::Key) -> Option<u32> {
    use egui::Key as K;
    let letters = [
        K::A,
        K::B,
        K::C,
        K::D,
        K::E,
        K::F,
        K::G,
        K::H,
        K::I,
        K::J,
        K::K,
        K::L,
        K::M,
        K::N,
        K::O,
        K::P,
        K::Q,
        K::R,
        K::S,
        K::T,
        K::U,
        K::V,
        K::W,
        K::X,
        K::Y,
        K::Z,
    ];
    if let Some(i) = letters.iter().position(|x| *x == k) {
        return Some(0x04 + i as u32);
    }
    let digits = [
        K::Num1,
        K::Num2,
        K::Num3,
        K::Num4,
        K::Num5,
        K::Num6,
        K::Num7,
        K::Num8,
        K::Num9,
        K::Num0,
    ];
    if let Some(i) = digits.iter().position(|x| *x == k) {
        return Some(0x1E + i as u32);
    }
    let f = [
        K::F1,
        K::F2,
        K::F3,
        K::F4,
        K::F5,
        K::F6,
        K::F7,
        K::F8,
        K::F9,
        K::F10,
        K::F11,
        K::F12,
    ];
    if let Some(i) = f.iter().position(|x| *x == k) {
        return Some(0x3A + i as u32);
    }
    let f2 = [
        K::F13,
        K::F14,
        K::F15,
        K::F16,
        K::F17,
        K::F18,
        K::F19,
        K::F20,
        K::F21,
        K::F22,
        K::F23,
        K::F24,
    ];
    if let Some(i) = f2.iter().position(|x| *x == k) {
        return Some(0x68 + i as u32);
    }
    Some(match k {
        K::Enter => 0x28,
        K::Escape => 0x29,
        K::Backspace => 0x2A,
        K::Tab => 0x2B,
        K::Space => 0x2C,
        K::Minus => 0x2D,
        K::Equals | K::Plus => 0x2E,
        K::OpenBracket | K::OpenCurlyBracket => 0x2F,
        K::CloseBracket | K::CloseCurlyBracket => 0x30,
        K::Backslash | K::Pipe => 0x31,
        K::Semicolon | K::Colon => 0x33,
        K::Quote => 0x34,
        K::Backtick => 0x35,
        K::Comma => 0x36,
        K::Period => 0x37,
        K::Slash | K::Questionmark => 0x38,
        K::Insert => 0x49,
        K::Home => 0x4A,
        K::PageUp => 0x4B,
        K::Delete => 0x4C,
        K::End => 0x4D,
        K::PageDown => 0x4E,
        K::ArrowRight => 0x4F,
        K::ArrowLeft => 0x50,
        K::ArrowDown => 0x51,
        K::ArrowUp => 0x52,
        _ => return None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn session(
    ctx: egui::Context,
    viewport: egui::ViewportId,
    paths: Paths,
    device_id: String,
    control: bool,
    shared: Arc<Mutex<Shared>>,
    mut up: mpsc::Receiver<Up>,
) {
    let io = match Client::attach(
        &paths,
        AttachRequest::RemoteView {
            device_id,
            control,
            max_fps: None,
            bitrate_kbps: None,
        },
    )
    .await
    {
        Ok(io) => io,
        Err(e) => {
            lock(&shared).ended = Some(e.to_string());
            return;
        }
    };
    let (mut rx, mut tx) = (io.reader, io.writer);
    let (ack_tx, mut ack_rx) = mpsc::channel::<pb::RemoteAck>(64);
    let writer = async move {
        loop {
            let body = tokio::select! {
                u = up.recv() => match u {
                    Some(Up::Input(events)) => Body::InputBatch(pb::InputBatch { events, sent_us: 0, want_ack: false }),
                    Some(Up::End) | None => {
                        let _ = write_envelope(&mut tx, &pb::Envelope::new(Body::RemoteEnd(pb::RemoteEnd {
                            reason: "viewer closed".into(),
                        }))).await;
                        break;
                    }
                },
                a = ack_rx.recv() => match a {
                    Some(a) => Body::RemoteAck(a),
                    None => break,
                },
            };
            if write_envelope(&mut tx, &pb::Envelope::new(body))
                .await
                .is_err()
            {
                break;
            }
        }
    };
    let sh = shared.clone();
    let reader = async move {
        let mut dec = match VideoDecoder::new() {
            Ok(d) => d,
            Err(e) => {
                lock(&sh).ended = Some(e.to_string());
                return;
            }
        };
        let mut rgba = Vec::new();
        let (mut frames, mut window) = (0u32, Instant::now());
        loop {
            let env = match read_envelope(&mut rx).await {
                Ok(e) => e,
                Err(_) => {
                    let mut s = lock(&sh);
                    if s.ended.is_none() {
                        s.ended = Some("The session ended.".into());
                    }
                    break;
                }
            };
            match env.body {
                Some(Body::RemoteAccept(a)) => {
                    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
                    for d in &a.displays {
                        x0 = x0.min(d.x);
                        y0 = y0.min(d.y);
                        x1 = x1.max(d.x + d.w);
                        y1 = y1.max(d.y + d.h);
                    }
                    let bounds = if a.displays.is_empty() {
                        (0.0, 0.0, 1.0, 1.0)
                    } else {
                        (x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32)
                    };
                    let mut s = lock(&sh);
                    s.accepted = Some(Accepted {
                        control: a.control,
                        note: a.note,
                        bounds,
                        displays: a
                            .displays
                            .iter()
                            .map(|d| (d.x as f32, d.y as f32, d.w as f32, d.h as f32))
                            .collect(),
                    });
                    s.status = "Connected, waiting for the first picture…".into();
                }
                Some(Body::VideoFrame(f)) => {
                    let t = Instant::now();
                    let decoded = tokio::task::block_in_place(|| dec.decode(&f.data, &mut rgba));
                    let ms = t.elapsed().as_secs_f32() * 1000.0;
                    if let Ok(Some((w, h))) = decoded {
                        let img = egui::ColorImage::from_rgba_unmultiplied(
                            [w as usize, h as usize],
                            &rgba,
                        );
                        frames += 1;
                        let mut s = lock(&sh);
                        s.image = Some(img);
                        s.decode_ms = if s.decode_ms == 0.0 {
                            ms
                        } else {
                            s.decode_ms * 0.9 + ms * 0.1
                        };
                        if window.elapsed().as_secs_f32() >= 1.0 {
                            s.recv_fps = frames as f32 / window.elapsed().as_secs_f32();
                            (frames, window) = (0, Instant::now());
                        }
                        drop(s);
                        let _ = ack_tx.try_send(pb::RemoteAck {
                            seq: f.seq,
                            capture_us: f.capture_us,
                        });
                        ctx.request_repaint_of(viewport);
                    }
                }
                Some(Body::RemoteStats(st)) => lock(&sh).stats = Some(st),
                Some(Body::Error(e)) => {
                    lock(&sh).ended = Some(e.message);
                    break;
                }
                Some(Body::RemoteEnd(e)) => {
                    lock(&sh).ended = Some(format!("Ended: {}", e.reason));
                    break;
                }
                _ => {}
            }
        }
        ctx.request_repaint_of(viewport);
    };
    tokio::select! {
        () = writer => {}
        () = reader => {}
    }
}

/// Texture coordinates of the host rectangle `v` inside the picture that
/// covers `b` (both x, y, w, h in host desktop coordinates).
fn crop_uv(b: (f32, f32, f32, f32), v: (f32, f32, f32, f32)) -> egui::Rect {
    let (bx, by, bw, bh) = b;
    let (vx, vy, vw, vh) = v;
    if bw <= 0.0 || bh <= 0.0 {
        return egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    }
    let x0 = ((vx - bx) / bw).clamp(0.0, 1.0);
    let y0 = ((vy - by) / bh).clamp(0.0, 1.0);
    let x1 = ((vx + vw - bx) / bw).clamp(x0 + 0.01, 1.0);
    let y1 = ((vy + vh - by) / bh).clamp(y0 + 0.01, 1.0);
    egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
}

#[cfg(test)]
mod crop_tests {
    use super::crop_uv;

    #[test]
    fn right_monitor_is_the_right_half() {
        let uv = crop_uv((0.0, 0.0, 3840.0, 1080.0), (1920.0, 0.0, 1920.0, 1080.0));
        assert_eq!(
            (uv.min.x, uv.max.x, uv.min.y, uv.max.y),
            (0.5, 1.0, 0.0, 1.0)
        );
    }
}
