//! Small reusable widgets.

use eframe::egui::{self, Color32, RichText};

use crate::theme;

/// Rounded card container.
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::group(ui.style())
        .fill(ui.visuals().faint_bg_color)
        .stroke(egui::Stroke::new(
            1.0,
            ui.visuals().widgets.noninteractive.bg_stroke.color,
        ))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A coloured status dot with a label.
pub fn status_dot(ui: &mut egui::Ui, color: Color32, label: &str) -> egui::Response {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.5, color);
        ui.label(RichText::new(label).color(ui.visuals().text_color()));
    })
    .response
}

pub fn section_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(title).size(22.0).strong());
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).weak());
    }
    ui.add_space(8.0);
}

pub fn empty_state(ui: &mut egui::Ui, title: &str, body: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(40.0);
        ui.label(RichText::new(title).size(16.0).strong());
        ui.label(RichText::new(body).weak());
        ui.add_space(40.0);
    });
}

pub fn transfer_status_color(status: &str) -> Color32 {
    match status {
        "completed" => theme::OK,
        "active" => theme::ACCENT,
        "retrying" | "paused" | "awaiting_consent" | "queued" => theme::WARN,
        "failed" | "cancelled" | "declined" => theme::ERR,
        _ => Color32::GRAY,
    }
}

pub fn human_status(status: &str) -> &'static str {
    match status {
        "awaiting_consent" => "Waiting for approval",
        "queued" => "Queued",
        "active" => "Transferring",
        "retrying" => "Reconnecting",
        "paused" => "Paused",
        "completed" => "Completed",
        "failed" => "Failed",
        "declined" => "Declined",
        "cancelled" => "Cancelled",
        _ => "Unknown",
    }
}

pub fn ago(ts: i64) -> String {
    let now = noosync_core::util::now_unix();
    let d = (now - ts).max(0);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        _ => format!("{} d ago", d / 86_400),
    }
}
