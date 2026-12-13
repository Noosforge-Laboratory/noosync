//! The dock: a small always-on-top window with one tile per connected
//! device. Drop files on a tile to send them there; "Send copied link"
//! opens the link you copied (Ctrl+L, Ctrl+C in a browser) on that device,
//! which moves a browser tab across.

use eframe::egui::{self, RichText};
use noosync_ipc::DeviceEntry;

use crate::theme;

/// What a drop on a tile carried (files, a web address, text).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DropData {
    pub files: Vec<std::path::PathBuf>,
    pub url: Option<String>,
    pub text: Option<String>,
}

#[cfg(windows)]
impl From<noosync_input::backend::DropData> for DropData {
    fn from(d: noosync_input::backend::DropData) -> Self {
        Self {
            files: d.files,
            url: d.url,
            text: d.text,
        }
    }
}

/// What to do with a drop on the tile of `device_id`: files are sent, a web
/// address opens there (a moved browser tab), text lands on its clipboard.
pub fn actions_for(device_id: &str, d: DropData) -> Vec<DockAction> {
    let mut out = Vec::new();
    if !d.files.is_empty() {
        out.push(DockAction::Files {
            device_id: device_id.to_string(),
            paths: d.files,
        });
    }
    if let Some(url) = d.url {
        out.push(DockAction::Link {
            device_id: device_id.to_string(),
            url,
        });
    } else if let Some(text) = d.text {
        out.push(DockAction::Text {
            device_id: device_id.to_string(),
            text,
        });
    }
    out
}

pub enum DockAction {
    Link {
        device_id: String,
        url: String,
    },
    Text {
        device_id: String,
        text: String,
    },
    Files {
        device_id: String,
        paths: Vec<std::path::PathBuf>,
    },
    CopiedLink {
        device_id: String,
    },
}

pub struct Dock {
    pub open: bool,
    viewport: egui::ViewportId,
    /// Tile under the pointer while files are dragged over the dock.
    hovered: Option<String>,
    pub actions: Vec<DockAction>,
    /// Windows: drops received by our own OLE drop target (links and tabs
    /// too, which the toolkit's own handler ignores), in screen pixels.
    #[cfg(windows)]
    native: Option<NativeDrops>,
    /// Linux: the dock as an X11 window (takes links and tabs too).
    #[cfg(target_os = "linux")]
    x11: Option<crate::dock_x11::X11Dock>,
    #[cfg(target_os = "linux")]
    x11_failed: bool,
}

#[cfg(windows)]
#[derive(Clone, Default)]
struct NativeDrops {
    dropped: std::sync::Arc<std::sync::Mutex<Vec<(noosync_input::backend::DropData, i32, i32)>>>,
    hover: std::sync::Arc<std::sync::Mutex<Option<(i32, i32)>>>,
}

#[cfg(windows)]
impl NativeDrops {
    fn register(hwnd: isize) -> Option<Self> {
        let n = Self::default();
        let (d, h) = (n.dropped.clone(), n.hover.clone());
        let on_drop: noosync_input::win_drop::DropFn = std::sync::Arc::new(move |data, x, y| {
            d.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((data, x, y));
        });
        let on_hover: noosync_input::win_drop::HoverFn = std::sync::Arc::new(move |over, x, y| {
            *h.lock().unwrap_or_else(|e| e.into_inner()) = over.then_some((x, y));
        });
        match noosync_input::win_drop::register(hwnd, on_drop, Some(on_hover)) {
            Ok(()) => Some(n),
            Err(e) => {
                tracing::warn!("dock: cannot accept drops ({e})");
                None
            }
        }
    }
}

impl Dock {
    pub fn new(open: bool) -> Self {
        Self {
            open,
            viewport: egui::ViewportId::from_hash_of("noosync-dock"),
            hovered: None,
            actions: Vec::new(),
            #[cfg(windows)]
            native: None,
            #[cfg(target_os = "linux")]
            x11: None,
            #[cfg(target_os = "linux")]
            x11_failed: false,
        }
    }
}

const TILE_H: f32 = 64.0;

impl Dock {
    pub fn show(&mut self, ctx: &egui::Context, devices: &[DeviceEntry]) {
        if !self.open {
            #[cfg(target_os = "linux")]
            if let Some(x) = self.x11.take() {
                x.close();
            }
            return;
        }
        let targets: Vec<&DeviceEntry> = devices.iter().filter(|d| d.trusted).collect();
        #[cfg(target_os = "linux")]
        {
            let tiles: Vec<crate::dock_x11::Tile> = targets
                .iter()
                .map(|d| crate::dock_x11::Tile {
                    device_id: d.device_id.clone(),
                    name: d.name.clone(),
                    connected: d.connected,
                })
                .collect();
            if self.x11.is_none() && !self.x11_failed {
                self.x11 = crate::dock_x11::X11Dock::open(tiles.clone());
                self.x11_failed = self.x11.is_none();
            }
            if let Some(x) = self.x11.as_mut() {
                if !x.is_open() {
                    // Closed by the user.
                    self.x11 = None;
                    self.open = false;
                    return;
                }
                x.set_tiles(tiles);
                self.actions.extend(x.take_actions());
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
        }
        let h = 44.0 + TILE_H * targets.len().max(1) as f32;
        let builder = egui::ViewportBuilder::default()
            .with_title("Noosync dock")
            .with_inner_size([250.0, h])
            .with_resizable(true)
            .with_window_level(egui::WindowLevel::AlwaysOnTop);
        // Windows: our own drop target replaces the toolkit's (files only).
        #[cfg(windows)]
        let builder = builder.with_drag_and_drop(false);
        ctx.show_viewport_immediate(self.viewport, builder, |ui, _| {
            let ctx = ui.ctx().clone();
            if ctx.input(|i| i.viewport().close_requested()) {
                self.open = false;
                return;
            }
            #[allow(unused_mut)]
            let (mut hovering, dropped, mut pointer) = ctx.input(|i| {
                (
                    !i.raw.hovered_files.is_empty(),
                    i.raw
                        .dropped_files
                        .iter()
                        .map(|f| f.path().to_path_buf())
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect::<Vec<_>>(),
                    i.pointer.latest_pos(),
                )
            });
            // Native drops (Windows): screen pixels to this window's points.
            #[allow(unused_mut)]
            let mut native: Vec<(DropData, Option<egui::Pos2>)> = Vec::new();
            #[cfg(windows)]
            {
                if self.native.is_none()
                    && let Some(h) = noosync_input::win_drop::find_window("Noosync dock")
                {
                    self.native = NativeDrops::register(h);
                }
                if let Some(n) = &self.native {
                    let ppp = ctx.pixels_per_point();
                    let origin = ctx.input(|i| i.viewport().inner_rect).map_or(egui::Pos2::ZERO, |r| r.min);
                    let to_local = |x: i32, y: i32| egui::pos2(x as f32 / ppp - origin.x, y as f32 / ppp - origin.y);
                    if let Some((x, y)) = *n.hover.lock().unwrap_or_else(|e| e.into_inner()) {
                        hovering = true;
                        pointer = Some(to_local(x, y));
                    }
                    for (d, x, y) in n.dropped.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
                        native.push((d.into(), Some(to_local(x, y))));
                    }
                }
            }
            egui::CentralPanel::default().show(ui, |ui| {
                ui.label(
                    RichText::new("Drop files, links or a browser tab's address-bar icon on a device")
                        .small()
                        .weak(),
                );
                ui.add_space(4.0);
                if targets.is_empty() {
                    ui.label(RichText::new("No paired devices yet.").weak());
                    return;
                }
                let mut rects = Vec::new();
                for d in &targets {
                    let hot = hovering && self.hovered.as_deref() == Some(d.device_id.as_str());
                    let frame = egui::Frame::group(ui.style())
                        .fill(if hot {
                            theme::ACCENT.gamma_multiply(0.35)
                        } else {
                            ui.visuals().faint_bg_color
                        })
                        .inner_margin(egui::Margin::same(8));
                    let r = frame.show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let dot = if d.connected { theme::OK } else { egui::Color32::GRAY };
                            ui.label(RichText::new("•").color(dot));
                            ui.label(RichText::new(&d.name).strong());
                        });
                        if ui
                            .small_button("Send copied link")
                            .on_hover_text(
                                "Copy a page's address (Ctrl+L, Ctrl+C), then click: it opens on this device.",
                            )
                            .clicked()
                        {
                            self.actions.push(DockAction::CopiedLink {
                                device_id: d.device_id.clone(),
                            });
                        }
                    });
                    rects.push((d.device_id.clone(), r.response.rect));
                }
                // Which tile the drag is over; with one device, that one.
                if let Some(p) = pointer
                    && let Some((id, _)) = rects.iter().find(|(_, r)| r.contains(p))
                {
                    self.hovered = Some(id.clone());
                } else if rects.len() == 1 {
                    self.hovered = rects.first().map(|(id, _)| id.clone());
                }
                let tile_at = |p: Option<egui::Pos2>| {
                    p.and_then(|p| rects.iter().find(|(_, r)| r.contains(p)))
                        .or_else(|| (rects.len() == 1).then(|| rects.first()).flatten())
                        .map(|(id, _)| id.clone())
                };
                if !dropped.is_empty()
                    && let Some(id) = self.hovered.clone().or_else(|| rects.first().map(|(id, _)| id.clone()))
                {
                    self.actions.push(DockAction::Files {
                        device_id: id,
                        paths: dropped,
                    });
                }
                for (d, at) in native {
                    if let Some(id) = tile_at(at) {
                        self.actions.extend(actions_for(&id, d));
                    }
                }
            });
            if hovering {
                ctx.request_repaint();
            }
        });
    }
}
