//! Application shell: navigation, prompts, notifications and drag-and-drop.

use std::time::Duration;

use eframe::egui::{self, RichText};
use noosync_core::Paths;
use noosync_core::util::format_bytes;

use crate::backend::{Backend, Command, lock};
use crate::{components, screens, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Overview,
    Devices,
    Workspace,
    Transfers,
    Security,
    Settings,
}

impl Screen {
    const ALL: [(Screen, &'static str); 6] = [
        (Screen::Overview, "Overview"),
        (Screen::Devices, "Devices"),
        (Screen::Workspace, "Workspace"),
        (Screen::Transfers, "File transfer"),
        (Screen::Security, "Security"),
        (Screen::Settings, "Settings"),
    ];
}

/// Per-window UI state that is not agent state.
#[derive(Default)]
pub struct UiState {
    pub manual_addr: String,
    pub selected_device: Option<String>,
    pub name_edit: Option<String>,
    pub rate_edit: String,
    pub max_file_edit: String,
    pub blocked_edit: String,
    /// Paired-device cards drawn this frame: (area, device id, name).
    pub drop_targets: Vec<(egui::Rect, String, String)>,
    pub audit_loaded: bool,
    /// A screen asked to open a viewer: (device id, name, control).
    pub open_viewer: Option<(String, String, bool)>,
    /// A device being dragged in the layout editor.
    pub layout_drag: Option<crate::layout_editor::LayoutDrag>,
    /// "Send link" box: device id and the text typed so far.
    pub link_edit: Option<(String, String)>,
    /// "Rename" box: device id and the name typed so far.
    pub alias_edit: Option<(String, String)>,
    /// Devices whose sound plays here (for the device cards).
    pub audio_listening: Vec<String>,
}

pub struct NoosyncApp {
    backend: Backend,
    screen: Screen,
    ui_state: UiState,
    capture: Option<Capture>,
    viewers: Vec<crate::viewer::Viewer>,
    dock: crate::dock::Dock,
}

/// Developer aid: `NOOSYNC_DESKTOP_CAPTURE=out.ppm` renders the window for a
/// few seconds, saves a screenshot (PPM) and exits. Used for documentation
/// and for verifying the UI on machines without screenshot tools.
struct Capture {
    path: std::path::PathBuf,
    started: std::time::Instant,
    requested: bool,
}

impl NoosyncApp {
    pub fn new(cc: &eframe::CreationContext<'_>, paths: Paths) -> Self {
        theme::apply(&cc.egui_ctx);
        let screen = match std::env::var("NOOSYNC_DESKTOP_SCREEN").as_deref() {
            Ok("devices") => Screen::Devices,
            Ok("workspace") => Screen::Workspace,
            Ok("transfers") => Screen::Transfers,
            Ok("security") => Screen::Security,
            Ok("settings") => Screen::Settings,
            _ => Screen::Overview,
        };
        if let Ok(theme) = std::env::var("NOOSYNC_DESKTOP_THEME") {
            cc.egui_ctx.set_theme(if theme == "light" {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            });
        }
        let capture = std::env::var_os("NOOSYNC_DESKTOP_CAPTURE").map(|p| Capture {
            path: p.into(),
            started: std::time::Instant::now(),
            requested: false,
        });
        Self {
            backend: Backend::start(cc.egui_ctx.clone(), paths),
            screen,
            ui_state: UiState::default(),
            capture,
            viewers: Vec::new(),
            dock: crate::dock::Dock::new(std::env::args().any(|a| a == "--dock")),
        }
    }
}

impl eframe::App for NoosyncApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.ui_state.drop_targets.clear();
        let state = self.backend.state.clone();
        let s = lock(&state);

        // Keyboard navigation: Ctrl+1..6 switch screens.
        ctx.input(|i| {
            for (n, (screen, _)) in Screen::ALL.iter().enumerate() {
                let key = [
                    egui::Key::Num1,
                    egui::Key::Num2,
                    egui::Key::Num3,
                    egui::Key::Num4,
                    egui::Key::Num5,
                    egui::Key::Num6,
                ][n];
                if i.modifiers.command && i.key_pressed(key) {
                    self.screen = *screen;
                }
            }
        });

        egui::Panel::left("nav")
            .exact_size(200.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::sidebar_fill(ui))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ui, |ui| {
                ui.label(
                    RichText::new("Noosync")
                        .size(22.0)
                        .strong()
                        .color(theme::ACCENT),
                );
                ui.label(RichText::new("One Workspace. Every Device.").small().weak());
                ui.add_space(16.0);
                for (screen, label) in Screen::ALL {
                    let mut text = RichText::new(label).size(15.0);
                    if screen == self.screen {
                        text = text.strong();
                    }
                    let badge = match screen {
                        Screen::Devices => s.pair_prompts.len(),
                        Screen::Transfers => {
                            s.transfer_prompts.len()
                                + s.transfers.iter().filter(|t| !t.is_finished()).count()
                        }
                        _ => 0,
                    };
                    let label = if badge > 0 {
                        format!("{label}  ({badge})")
                    } else {
                        label.to_string()
                    };
                    let _ = text;
                    if ui
                        .add_sized(
                            [ui.available_width(), 30.0],
                            egui::Button::selectable(screen == self.screen, label),
                        )
                        .clicked()
                    {
                        self.screen = screen;
                    }
                }
                ui.add_space(10.0);
                if ui
                    .add_sized([ui.available_width(), 30.0], egui::Button::new("Dock"))
                    .on_hover_text("A small always-on-top window: drop files on a device, or send it the link you copied.")
                    .clicked()
                {
                    self.dock.open = !self.dock.open;
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if s.connected {
                        components::status_dot(ui, theme::OK, "Agent running");
                    } else {
                        components::status_dot(ui, theme::ERR, "Agent not running");
                    }
                    if let Some(st) = &s.status {
                        ui.label(RichText::new(&st.device_name).weak());
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::same(20)),
            )
            .show(ui, |ui| {
                if !s.connected {
                    agent_offline(ui, s.connection_error.as_deref(), &self.backend);
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Always visible while someone watches or controls this screen.
                        if let Some(r) = &s.remote {
                            for h in &r.hosting {
                                egui::Frame::new()
                                    .fill(theme::WARN.gamma_multiply(0.25))
                                    .inner_margin(egui::Margin::same(8))
                                    .corner_radius(6.0)
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(if h.control {
                                                    format!("{} is controlling this screen", h.name)
                                                } else {
                                                    format!("{} is viewing this screen", h.name)
                                                })
                                                .strong(),
                                            );
                                            if ui.button("Disconnect").clicked() {
                                                self.backend.send(Command::RemoteDisconnect(
                                                    h.device_id.clone(),
                                                ));
                                            }
                                        });
                                    });
                                ui.add_space(8.0);
                            }
                        }
                        // Who hears this computer, and whose sound plays here.
                        if let Some(a) = &s.audio {
                            for p in &a.serving {
                                components::card(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} is hearing this computer's sound.",
                                                p.name
                                            ))
                                            .strong(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("Stop and block").clicked() {
                                                    self.backend.send(Command::SetCapability {
                                                        device_id: p.device_id.clone(),
                                                        capability: "AUDIO".into(),
                                                        on: false,
                                                    });
                                                }
                                            },
                                        );
                                    });
                                });
                                ui.add_space(6.0);
                            }
                            for p in &a.listening {
                                components::card(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let st = if p.state == "playing" {
                                            format!("playing ({:.0} ms buffered)", p.buffered_ms)
                                        } else {
                                            p.state.clone()
                                        };
                                        ui.label(
                                            RichText::new(format!("Sound from {}: {st}", p.name))
                                                .strong(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("Stop").clicked() {
                                                    self.backend.send(Command::AudioListen {
                                                        device_id: p.device_id.clone(),
                                                        on: false,
                                                    });
                                                }
                                            },
                                        );
                                    });
                                });
                                ui.add_space(6.0);
                            }
                        }
                        // Links other devices sent: shown, never opened on their own.
                        for l in s.links.iter().take(3) {
                            components::card(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let what = if l.title.is_empty() { &l.url } else { &l.title };
                                    ui.label(
                                        RichText::new(format!("{} sent a link:", l.name)).strong(),
                                    );
                                    ui.label(what.as_str()).on_hover_text(&l.url);
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.button("Dismiss").clicked() {
                                                self.backend.send(Command::DismissLink {
                                                    id: l.id.clone(),
                                                });
                                            }
                                            if ui.button("Copy").clicked() {
                                                ui.ctx().copy_text(l.url.clone());
                                            }
                                            if ui
                                                .button("Open")
                                                .on_hover_text(format!(
                                                    "Open {} in your browser",
                                                    l.url
                                                ))
                                                .clicked()
                                            {
                                                ui.ctx().open_url(egui::OpenUrl::new_tab(&l.url));
                                                self.backend.send(Command::DismissLink {
                                                    id: l.id.clone(),
                                                });
                                            }
                                        },
                                    );
                                });
                            });
                            ui.add_space(6.0);
                        }
                        match self.screen {
                            Screen::Overview => {
                                screens::overview(ui, &s, &self.backend, &mut self.ui_state)
                            }
                            Screen::Devices => {
                                screens::devices(ui, &s, &self.backend, &mut self.ui_state)
                            }
                            Screen::Workspace => {
                                screens::workspace(ui, &s, &self.backend, &mut self.ui_state)
                            }
                            Screen::Transfers => {
                                screens::transfers(ui, &s, &self.backend, &mut self.ui_state)
                            }
                            Screen::Security => {
                                screens::security(ui, &s, &self.backend, &mut self.ui_state)
                            }
                            Screen::Settings => {
                                screens::settings(ui, &s, &self.backend, &mut self.ui_state)
                            }
                        }
                    });
            });

        let remote_prompt = s.remote.as_ref().and_then(|r| r.pending.first().cloned());
        // Pairing prompt (one at a time).
        if let Some(p) = remote_prompt {
            egui::Modal::new(egui::Id::unique(("remote", &p.request_id))).show(&ctx, |ui| {
                ui.set_width(400.0);
                ui.label(RichText::new("Screen sharing request").size(18.0).strong());
                ui.label(if p.control {
                    format!("{} wants to see and control this screen.", p.name)
                } else {
                    format!("{} wants to see this screen.", p.name)
                });
                ui.label(
                    RichText::new(format!(
                        "Declined automatically in {} s. You can end the session at any time.",
                        p.expires_in_secs
                    ))
                    .small()
                    .weak(),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Allow").strong()).clicked() {
                        self.backend.send(Command::RemoteDecision {
                            request_id: p.request_id.clone(),
                            accept: true,
                        });
                    }
                    if ui.button("Decline").clicked() {
                        self.backend.send(Command::RemoteDecision {
                            request_id: p.request_id.clone(),
                            accept: false,
                        });
                    }
                });
            });
            ctx.request_repaint_after(Duration::from_secs(1));
        } else if let Some(p) = s.pair_prompts.first().cloned() {
            egui::Modal::new(egui::Id::unique(("pair", &p.pair_id))).show(&ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new(if p.initiated_locally { "Pairing" } else { "Pairing request" }).size(18.0).strong());
                ui.label(format!("{} ({})", p.device_name, p.remote_addr));
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(&p.code).size(40.0).monospace().strong().color(theme::ACCENT));
                });
                ui.add_space(10.0);
                ui.label("Check that the other device shows exactly the same code. Only confirm if it matches.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Codes match — pair").strong()).clicked() {
                        self.backend.send(Command::PairDecision { pair_id: p.pair_id.clone(), accept: true });
                    }
                    if ui.button("Cancel").clicked() {
                        self.backend.send(Command::PairDecision { pair_id: p.pair_id.clone(), accept: false });
                    }
                });
            });
        } else if let Some(t) = s.transfer_prompts.first().cloned() {
            egui::Modal::new(egui::Id::unique(("xfer", &t.transfer_id))).show(&ctx, |ui| {
                ui.set_width(420.0);
                ui.label(RichText::new("Incoming files").size(18.0).strong());
                ui.label(format!(
                    "{} wants to send {} file(s), {}.",
                    t.device_name,
                    t.file_count,
                    format_bytes(t.total_bytes)
                ));
                for p in &t.preview {
                    ui.label(RichText::new(p).monospace().weak());
                }
                ui.label(RichText::new(format!("Saved to {}", t.destination.display())).small());
                ui.label(
                    RichText::new("Received files are never opened or executed automatically.")
                        .small()
                        .weak(),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Accept").strong()).clicked() {
                        self.backend.send(Command::TransferDecision {
                            transfer_id: t.transfer_id.clone(),
                            accept: true,
                        });
                    }
                    if ui.button("Decline").clicked() {
                        self.backend.send(Command::TransferDecision {
                            transfer_id: t.transfer_id.clone(),
                            accept: false,
                        });
                    }
                });
            });
        }

        // Drag and drop onto the window sends to the selected paired device.
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        // A drop onto a paired device's card goes to that device; anywhere
        // else it goes to the selected device. (While dragging, some
        // platforms do not report the pointer position; then the selected
        // device is used.)
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let card_target = pointer.and_then(|p| {
            self.ui_state
                .drop_targets
                .iter()
                .find(|(r, ..)| r.contains(p))
                .map(|(_, id, name)| (id.clone(), name.clone()))
        });
        let target = card_target.or_else(|| {
            self.ui_state
                .selected_device
                .as_ref()
                .and_then(|id| s.devices.iter().find(|d| &d.device_id == id && d.trusted))
                .map(|d| (d.device_id.clone(), d.name.clone()))
        });
        if hovering {
            let msg = match &target {
                Some((_, name)) => format!("Drop to send to {name}"),
                None => "Drop onto a paired device's card, or select a device first".to_string(),
            };
            egui::Area::new(egui::Id::unique("drop-hint"))
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(&ctx, |ui| {
                    components::card(ui, |ui| ui.label(RichText::new(msg).size(18.0).strong()));
                });
        }
        let notices: Vec<_> = s.notices.clone();
        let any_active = s.transfers.iter().any(|t| !t.is_finished());
        drop(s);
        if !dropped.is_empty() {
            match target {
                Some((id, _)) => self.backend.send(Command::Send {
                    device_id: id,
                    paths: dropped,
                }),
                None => lock(&state).notices.push(crate::backend::Notice {
                    text: "Select a paired device before dropping files.".into(),
                    error: true,
                    at: std::time::Instant::now(),
                }),
            }
        }

        // Notifications (bottom-right, auto-expire).
        let live: Vec<_> = notices
            .iter()
            .filter(|n| n.at.elapsed() < Duration::from_secs(6))
            .collect();
        if !live.is_empty() {
            egui::Area::new(egui::Id::unique("notices"))
                .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
                .show(&ctx, |ui| {
                    for n in live {
                        components::card(ui, |ui| {
                            ui.set_max_width(360.0);
                            let color = if n.error {
                                theme::ERR
                            } else {
                                ui.visuals().text_color()
                            };
                            ui.label(RichText::new(&n.text).color(color));
                        });
                    }
                });
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if any_active {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if let Some((id, name, control)) = self.ui_state.open_viewer.take() {
            if let Some(v) = self
                .viewers
                .iter_mut()
                .find(|v| v.device_id == id && v.open)
            {
                v.send_input = control;
            } else {
                self.viewers.push(crate::viewer::Viewer::spawn(
                    &ctx,
                    self.backend.paths.clone(),
                    id,
                    name,
                    control,
                ));
            }
        }
        for v in &mut self.viewers {
            v.show(&ctx);
        }
        for v in &mut self.viewers {
            if !v.dropped.is_empty() {
                self.backend.send(Command::Send {
                    device_id: v.device_id.clone(),
                    paths: std::mem::take(&mut v.dropped),
                });
            }
        }
        self.viewers.retain(|v| v.open);
        let devices = lock(&self.backend.state).devices.clone();
        self.dock.show(&ctx, &devices);
        for a in std::mem::take(&mut self.dock.actions) {
            match a {
                crate::dock::DockAction::Files { device_id, paths } => {
                    self.backend.send(Command::Send { device_id, paths });
                }
                crate::dock::DockAction::CopiedLink { device_id } => {
                    self.backend.send(Command::SendCopiedLink { device_id });
                }
                crate::dock::DockAction::Link { device_id, url } => {
                    self.backend.send(Command::SendLink { device_id, url });
                }
                crate::dock::DockAction::Text { device_id, text } => {
                    self.backend.send(Command::SendText { device_id, text });
                }
            }
        }
        self.handle_capture(&ctx);
    }
}

impl NoosyncApp {
    fn handle_capture(&mut self, ctx: &egui::Context) {
        let Some(c) = self.capture.as_mut() else {
            return;
        };
        if !c.requested && c.started.elapsed() > Duration::from_secs(4) {
            c.requested = true;
            let path = c.path.clone();
            let ctx2 = ctx.clone();
            let cb = egui::ScreenshotCallback::new(move |image| {
                save_ppm(&path, &image);
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(cb));
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

fn save_ppm(path: &std::path::Path, image: &egui::ColorImage) {
    let [w, h] = image.resolution();
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for px in image.pixels() {
        out.extend_from_slice(&[px.r(), px.g(), px.b()]);
    }
    if let Err(e) = std::fs::write(path, out) {
        tracing::error!("cannot save capture: {e}");
    }
}

fn agent_offline(ui: &mut egui::Ui, error: Option<&str>, backend: &Backend) {
    ui.vertical_centered(|ui| {
        ui.add_space(80.0);
        ui.label(RichText::new("The Noosync agent is not running").size(20.0).strong());
        ui.label(RichText::new("The agent runs in the background and does the actual networking and file transfer.").weak());
        if let Some(e) = error {
            ui.label(RichText::new(e).small().weak());
        }
        ui.add_space(12.0);
        if ui.button(RichText::new("Start agent").strong()).clicked() {
            backend.send(Command::StartAgent);
        }
        ui.label(RichText::new("Or run `noosyncd` yourself. This window reconnects automatically.").small().weak());
    });
}
