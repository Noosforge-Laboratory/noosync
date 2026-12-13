//! Drag-and-drop editor for where other devices sit around this desktop.
//!
//! This desktop is drawn from its real monitors. Each placed device is drawn
//! against the stretch of edge that leads to it (its zone), scaled to the
//! zone's length with the device's own aspect ratio. Dragging a device box
//! (or a chip from the tray) previews the edge and stretch it would take;
//! dropping it there saves the placement. Dropping it on the tray removes it.

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use noosync_ipc::{DeviceEntry, KvmInfo, KvmPlacement, ScreenRect};

use crate::backend::{Backend, Command};
use crate::theme;

/// A device being dragged: which one, its size in world pixels, and where
/// inside the box it was grabbed (fraction of the box).
#[derive(Debug, Clone)]
pub struct LayoutDrag {
    device_id: String,
    name: String,
    world: Vec2,
    grab: Vec2,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    edge: &'static str,
    start: f32,
    end: f32,
}

const FALLBACK: ScreenRect = ScreenRect {
    x: 0,
    y: 0,
    w: 1920,
    h: 1080,
};
const GAP: f32 = 0.04;

fn bounds(d: &[ScreenRect]) -> Rect {
    let mut it = d.iter().filter(|r| r.w > 0 && r.h > 0);
    let Some(f) = it.next() else {
        return rect_of(&FALLBACK);
    };
    it.fold(rect_of(f), |acc, r| acc.union(rect_of(r)))
}

fn rect_of(r: &ScreenRect) -> Rect {
    Rect::from_min_size(
        Pos2::new(r.x as f32, r.y as f32),
        Vec2::new(r.w as f32, r.h as f32),
    )
}

fn aspect(d: &[ScreenRect]) -> f32 {
    let b = bounds(d);
    (b.width() / b.height().max(1.0)).clamp(0.2, 8.0)
}

/// World rectangle of a device placed in `p` around local bounds `b`.
fn placed_rect(b: Rect, p: Placement, aspect: f32) -> Rect {
    let gap = GAP * b.width().max(b.height());
    match p.edge {
        "left" | "right" => {
            let h = (p.end - p.start) * b.height();
            let w = h * aspect;
            let y = b.top() + p.start * b.height();
            let x = if p.edge == "left" {
                b.left() - gap - w
            } else {
                b.right() + gap
            };
            Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h))
        }
        _ => {
            let w = (p.end - p.start) * b.width();
            let h = w / aspect;
            let x = b.left() + p.start * b.width();
            let y = if p.edge == "top" {
                b.top() - gap - h
            } else {
                b.bottom() + gap
            };
            Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h))
        }
    }
}

/// Which edge and stretch a box dropped at world rect `r` would take.
fn snap(b: Rect, r: Rect) -> Placement {
    let c = r.center();
    let dx = (c.x - b.center().x) / b.width().max(1.0);
    let dy = (c.y - b.center().y) / b.height().max(1.0);
    let range = |lo: f32, hi: f32, from: f32, len: f32| {
        let mut s = ((lo - from) / len).clamp(0.0, 1.0);
        let mut e = ((hi - from) / len).clamp(0.0, 1.0);
        if e - s < 0.1 {
            // Too small to aim at: keep a tenth of the edge around the drop.
            let mid = ((s + e) / 2.0).clamp(0.05, 0.95);
            (s, e) = (mid - 0.05, mid + 0.05);
        }
        // Snap the ends to the corners and the middle.
        for snap in [0.0, 0.5, 1.0] {
            if (s - snap).abs() < 0.04 {
                s = snap;
            }
            if (e - snap).abs() < 0.04 {
                e = snap;
            }
        }
        (s, e)
    };
    if dx.abs() >= dy.abs() {
        let (start, end) = range(r.top(), r.bottom(), b.top(), b.height());
        Placement {
            edge: if dx < 0.0 { "left" } else { "right" },
            start,
            end,
        }
    } else {
        let (start, end) = range(r.left(), r.right(), b.left(), b.width());
        Placement {
            edge: if dy < 0.0 { "top" } else { "bottom" },
            start,
            end,
        }
    }
}

fn edge_static(e: &str) -> &'static str {
    match e {
        "left" => "left",
        "top" => "top",
        "bottom" => "bottom",
        _ => "right",
    }
}

pub fn layout_editor(
    ui: &mut egui::Ui,
    k: &KvmInfo,
    paired: &[&DeviceEntry],
    backend: &Backend,
    drag: &mut Option<LayoutDrag>,
) {
    let local = if k.displays.is_empty() {
        vec![FALLBACK]
    } else {
        k.displays.clone()
    };
    let b = bounds(&local);
    let placed: Vec<(Rect, &noosync_ipc::KvmNeighborInfo, f32)> = k
        .neighbors
        .iter()
        .map(|n| {
            let a = aspect(&n.displays);
            let p = Placement {
                edge: edge_static(&n.edge),
                start: n.start,
                end: n.end,
            };
            (placed_rect(b, p, a), n, a)
        })
        .collect();

    // World area: local desktop, every placed device, and some room on each
    // side to drop a new one (dropping only needs to be on the right side;
    // the edge and stretch are snapped).
    let room = b.width().min(b.height() * 2.0) * 0.35;
    let mut world = b.expand(room);
    for (r, _, _) in &placed {
        world = world.union(r.expand(room * 0.25));
    }
    let width = ui.available_width().max(320.0);
    let height = (width * world.height() / world.width()).clamp(200.0, 360.0);
    let (canvas, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let scale = (canvas.width() / world.width()).min(canvas.height() / world.height());
    let offset = canvas.center() - world.center().to_vec2() * scale;
    let to_screen = |r: Rect| {
        Rect::from_min_max(
            offset + r.min.to_vec2() * scale,
            offset + r.max.to_vec2() * scale,
        )
    };
    let to_world = |p: Pos2| ((p - offset) / scale).to_pos2();
    let painter = ui.painter_at(canvas);
    painter.rect_filled(canvas, 8.0, ui.visuals().extreme_bg_color);

    // This desktop, monitor by monitor.
    for (i, m) in local.iter().enumerate() {
        let r = to_screen(rect_of(m)).shrink(1.0);
        painter.rect(
            r,
            4.0,
            theme::ACCENT.linear_multiply(0.22),
            Stroke::new(1.5, theme::ACCENT),
            StrokeKind::Inside,
        );
        painter.text(
            r.center() - Vec2::new(0.0, 8.0),
            egui::Align2::CENTER_CENTER,
            if local.len() > 1 {
                format!("This computer · {}", i + 1)
            } else {
                "This computer".to_string()
            },
            egui::FontId::proportional(13.0),
            ui.visuals().strong_text_color(),
        );
        painter.text(
            r.center() + Vec2::new(0.0, 9.0),
            egui::Align2::CENTER_CENTER,
            format!("{}×{}", m.w, m.h),
            egui::FontId::proportional(11.0),
            ui.visuals().weak_text_color(),
        );
    }

    let pointer = ui.ctx().pointer_interact_pos();
    let device_box = |painter: &egui::Painter,
                      r: Rect,
                      name: &str,
                      sub: &str,
                      color: Color32,
                      displays: &[ScreenRect]| {
        painter.rect(
            r,
            4.0,
            color.linear_multiply(0.18),
            Stroke::new(1.5, color),
            StrokeKind::Inside,
        );
        // The device's own monitors, when known.
        if displays.len() > 1 {
            let db = bounds(displays);
            for m in displays {
                let mr = rect_of(m);
                let f = |p: Pos2| {
                    Pos2::new(
                        r.left() + (p.x - db.left()) / db.width() * r.width(),
                        r.top() + (p.y - db.top()) / db.height() * r.height(),
                    )
                };
                painter.rect_stroke(
                    Rect::from_min_max(f(mr.min), f(mr.max)).shrink(2.0),
                    2.0,
                    Stroke::new(1.0, color.linear_multiply(0.6)),
                    StrokeKind::Inside,
                );
            }
        }
        painter.text(
            r.center() - Vec2::new(0.0, 7.0),
            egui::Align2::CENTER_CENTER,
            name,
            egui::FontId::proportional(13.0),
            Color32::WHITE,
        );
        painter.text(
            r.center() + Vec2::new(0.0, 9.0),
            egui::Align2::CENTER_CENTER,
            sub,
            egui::FontId::proportional(11.0),
            color,
        );
    };

    let mut start_drag: Option<LayoutDrag> = None;
    for (wr, n, a) in &placed {
        let r = to_screen(*wr);
        let dragging_this = drag.as_ref().is_some_and(|d| d.device_id == n.device_id);
        let resp = ui.interact(
            r,
            ui.scope_id().with(("kvm-dev", &n.device_id)),
            Sense::click_and_drag(),
        );
        let (color, sub) = if n.ready {
            (theme::OK, "ready".to_string())
        } else {
            (
                theme::WARN,
                n.problem.clone().unwrap_or_else(|| "connecting…".into()),
            )
        };
        if !dragging_this {
            let sub = match n.displays.first() {
                Some(_) if n.ready => {
                    let db = bounds(&n.displays);
                    format!("{}×{} · ready", db.width() as i32, db.height() as i32)
                }
                _ => sub,
            };
            device_box(&painter, r, &n.name, &sub, color, &n.displays);
        }
        if resp.drag_started()
            && let Some(p) = pointer
        {
            start_drag = Some(LayoutDrag {
                device_id: n.device_id.clone(),
                name: n.name.clone(),
                world: wr.size(),
                grab: Vec2::new((p.x - r.left()) / r.width(), (p.y - r.top()) / r.height()),
            });
        }
        let _ = a;
        resp.on_hover_text("Drag to move. Drop on the tray below to remove.");
    }

    // Tray of paired devices not placed yet.
    ui.add_space(6.0);
    let unplaced: Vec<&&DeviceEntry> = paired
        .iter()
        .filter(|d| !k.neighbors.iter().any(|n| n.device_id == d.device_id))
        .collect();
    let tray = ui
        .horizontal_wrapped(|ui| {
            ui.label(RichText::new("Devices:").weak());
            if unplaced.is_empty() {
                ui.label(
                    RichText::new(if paired.is_empty() {
                        "pair a device first"
                    } else {
                        "all placed (drop one here to remove it)"
                    })
                    .weak(),
                );
            }
            for d in &unplaced {
                let resp = ui
                    .add(egui::Button::new(format!("+ {}", d.name)).sense(Sense::click_and_drag()));
                if resp.drag_started() {
                    // A new device enters at full edge height, 16:9.
                    start_drag = Some(LayoutDrag {
                        device_id: d.device_id.clone(),
                        name: d.name.clone(),
                        world: Vec2::new(b.height() * 16.0 / 9.0, b.height()),
                        grab: Vec2::new(0.5, 0.5),
                    });
                }
                resp.on_hover_text("Drag onto an edge of this computer");
            }
        })
        .response
        .rect;
    if let Some(s) = start_drag {
        *drag = Some(s);
    }

    // Drag preview and drop.
    let Some(d) = drag.clone() else {
        return;
    };
    let Some(p) = pointer else {
        return;
    };
    let size = d.world * scale;
    let ghost = Rect::from_min_size(p - Vec2::new(d.grab.x * size.x, d.grab.y * size.y), size);
    let over_canvas = canvas.contains(p);
    let preview = over_canvas.then(|| {
        let wr = Rect::from_min_max(to_world(ghost.min), to_world(ghost.max));
        snap(b, wr)
    });
    let fg = ui.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        ui.scope_id().with("kvm-drag"),
    ));
    if let Some(pl) = preview {
        // Highlight the stretch of edge it would take and where it would sit.
        let seg = match pl.edge {
            "left" => [
                Pos2::new(b.left(), b.top() + pl.start * b.height()),
                Pos2::new(b.left(), b.top() + pl.end * b.height()),
            ],
            "right" => [
                Pos2::new(b.right(), b.top() + pl.start * b.height()),
                Pos2::new(b.right(), b.top() + pl.end * b.height()),
            ],
            "top" => [
                Pos2::new(b.left() + pl.start * b.width(), b.top()),
                Pos2::new(b.left() + pl.end * b.width(), b.top()),
            ],
            _ => [
                Pos2::new(b.left() + pl.start * b.width(), b.bottom()),
                Pos2::new(b.left() + pl.end * b.width(), b.bottom()),
            ],
        };
        let a = d.world.x / d.world.y.max(1.0);
        let target = to_screen(placed_rect(b, pl, a));
        fg.rect_stroke(
            target,
            4.0,
            Stroke::new(1.5, theme::ACCENT.linear_multiply(0.7)),
            StrokeKind::Inside,
        );
        let s0 = offset + seg[0].to_vec2() * scale;
        let s1 = offset + seg[1].to_vec2() * scale;
        fg.line_segment([s0, s1], Stroke::new(5.0, theme::OK));
        let label = if pl.start <= 0.0 && pl.end >= 1.0 {
            format!("{} edge", pl.edge)
        } else {
            format!(
                "{} edge, {:.0}–{:.0}%",
                pl.edge,
                pl.start * 100.0,
                pl.end * 100.0
            )
        };
        fg.text(
            target.center() + Vec2::new(0.0, 24.0),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(12.0),
            theme::OK,
        );
    }
    device_box(
        &fg,
        ghost,
        &d.name,
        if over_canvas {
            "drop to place"
        } else {
            "drop on the tray to remove"
        },
        theme::ACCENT,
        &[],
    );

    if ui.input(|i| i.pointer.any_released()) {
        *drag = None;
        if let Some(pl) = preview {
            backend.send(Command::Kvm {
                enabled: None,
                place: Some(KvmPlacement {
                    device_id: d.device_id.clone(),
                    edge: pl.edge.to_string(),
                    start: Some(pl.start),
                    end: Some(pl.end),
                }),
                unplace: None,
                clipboard: None,
                pointer: None,
            });
        } else if tray.expand(16.0).contains(p)
            && k.neighbors.iter().any(|n| n.device_id == d.device_id)
        {
            backend.send(Command::Kvm {
                enabled: None,
                place: None,
                unplace: Some(d.device_id.clone()),
                clipboard: None,
                pointer: None,
            });
        }
    } else {
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b() -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0))
    }

    #[test]
    fn snapping_picks_the_nearest_side_and_stretch() {
        // A full-height box right of the desktop takes the whole right edge.
        let r = Rect::from_min_size(Pos2::new(2000.0, 0.0), Vec2::new(1920.0, 1080.0));
        assert_eq!(
            snap(b(), r),
            Placement {
                edge: "right",
                start: 0.0,
                end: 1.0
            }
        );
        // A half-height box low on the left takes the lower half.
        let r = Rect::from_min_size(Pos2::new(-1000.0, 545.0), Vec2::new(960.0, 540.0));
        assert_eq!(
            snap(b(), r),
            Placement {
                edge: "left",
                start: 0.5,
                end: 1.0
            }
        );
        // Above the desktop: top edge.
        let r = Rect::from_min_size(Pos2::new(0.0, -1200.0), Vec2::new(1920.0, 1080.0));
        assert_eq!(snap(b(), r).edge, "top");
    }

    #[test]
    fn placement_round_trips_through_the_drawn_box() {
        for edge in ["left", "right", "top", "bottom"] {
            let p = Placement {
                edge,
                start: 0.25,
                end: 0.75,
            };
            let r = placed_rect(b(), p, 16.0 / 9.0);
            assert_eq!(snap(b(), r), p, "{edge}");
        }
    }
}
