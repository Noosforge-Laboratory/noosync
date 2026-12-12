//! Visual style: restrained, high-contrast, consistent in dark and light.

use eframe::egui::{self, Color32, CornerRadius, Stroke, Visuals};

pub const ACCENT: Color32 = Color32::from_rgb(0x3d, 0x8b, 0xfd);
pub const OK: Color32 = Color32::from_rgb(0x2f, 0xb3, 0x6e);
pub const WARN: Color32 = Color32::from_rgb(0xe0, 0x9b, 0x2d);
pub const ERR: Color32 = Color32::from_rgb(0xe5, 0x48, 0x4d);

pub fn apply(ctx: &egui::Context) {
    ctx.style_mut_of(egui::Theme::Dark, |s| tune(s, true));
    ctx.style_mut_of(egui::Theme::Light, |s| tune(s, false));
}

fn tune(style: &mut egui::Style, dark: bool) {
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.selection.bg_fill = ACCENT.linear_multiply(if dark { 0.55 } else { 0.35 });
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    let r = CornerRadius::same(6);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    v.window_corner_radius = CornerRadius::same(10);
    if dark {
        v.panel_fill = Color32::from_rgb(0x17, 0x19, 0x1d);
        v.window_fill = Color32::from_rgb(0x1e, 0x21, 0x26);
        v.extreme_bg_color = Color32::from_rgb(0x11, 0x13, 0x16);
        v.faint_bg_color = Color32::from_rgb(0x1f, 0x22, 0x27);
    } else {
        v.panel_fill = Color32::from_rgb(0xf6, 0xf7, 0xf9);
        v.window_fill = Color32::WHITE;
        v.faint_bg_color = Color32::from_rgb(0xee, 0xf0, 0xf3);
    }
    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.interact_size.y = 26.0;
}

pub fn sidebar_fill(ui: &egui::Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(0x12, 0x14, 0x17)
    } else {
        Color32::from_rgb(0xe9, 0xec, 0xf0)
    }
}
