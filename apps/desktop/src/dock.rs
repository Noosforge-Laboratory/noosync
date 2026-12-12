//! The dock: a small always-on-top window with one tile per connected
//! device. Drop files on a tile to send them there; "Send copied link"
//! opens the link you copied (Ctrl+L, Ctrl+C in a browser) on that device,
//! which moves a browser tab across.

use eframe::egui::{self, RichText};
use noosync_ipc::DeviceEntry;

use crate::theme;

pub enum DockAction {
    SendFiles {
        device_id: String,
        paths: Vec<std::path::PathBuf>,
    },
    SendCopiedLink {
        device_id: String,
    },
}

pub struct Dock {
    pub open: bool,
    viewport: egui::ViewportId,
    /// Tile under the pointer while files are dragged over the dock.
    hovered: Option<String>,
    pub actions: Vec<DockAction>,
}

impl Dock {
    pub fn new(open: bool) -> Self {
        Self {
            open,
            viewport: egui::ViewportId::from_hash_of("noosync-dock"),
            hovered: None,
            actions: Vec::new(),
        }
    }
}

const TILE_H: f32 = 64.0;

impl Dock {
    pub fn show(&mut self, ctx: &egui::Context, devices: &[DeviceEntry]) {
        if !self.open {
            return;
        }
        let targets: Vec<&DeviceEntry> = devices.iter().filter(|d| d.trusted).collect();
        let h = 44.0 + TILE_H * targets.len().max(1) as f32;
        let builder = egui::ViewportBuilder::default()
            .with_title("Noosync dock")
            .with_inner_size([250.0, h])
            .with_resizable(true)
            .with_window_level(egui::WindowLevel::AlwaysOnTop);
        ctx.show_viewport_immediate(self.viewport, builder, |ui, _| {
            let ctx = ui.ctx().clone();
            if ctx.input(|i| i.viewport().close_requested()) {
                self.open = false;
                return;
            }
            let (hovering, dropped, pointer) = ctx.input(|i| {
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
            egui::CentralPanel::default().show(ui, |ui| {
                ui.label(
                    RichText::new("Drop files on a device to send them")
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
                            self.actions.push(DockAction::SendCopiedLink {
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
                if !dropped.is_empty()
                    && let Some(id) = self.hovered.clone().or_else(|| rects.first().map(|(id, _)| id.clone()))
                {
                    self.actions.push(DockAction::SendFiles {
                        device_id: id,
                        paths: dropped,
                    });
                }
            });
            if hovering {
                ctx.request_repaint();
            }
        });
    }
}
