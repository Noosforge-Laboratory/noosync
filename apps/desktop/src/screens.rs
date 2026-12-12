//! Screens. Each renders only data reported by the agent.

use eframe::egui::{self, RichText};
use noosync_core::util::format_bytes;
use noosync_ipc::{DeviceEntry, PeerTarget, SettingsUpdate, TransferInfo};

use crate::app::UiState;
use crate::backend::{Backend, Command, State};
use crate::components::{
    ago, card, empty_state, human_status, section_title, status_dot, transfer_status_color,
};
use crate::theme;

fn device_state(d: &DeviceEntry) -> (egui::Color32, &'static str) {
    match (d.trusted, d.connected, d.discovered) {
        (true, true, _) => (theme::OK, "Paired · connected"),
        (true, false, true) => (theme::OK, "Paired · online"),
        (true, false, false) => (egui::Color32::GRAY, "Paired · offline"),
        (false, _, _) => (theme::WARN, "Not paired"),
    }
}

pub fn overview(ui: &mut egui::Ui, s: &State, backend: &Backend, ui_state: &mut UiState) {
    section_title(
        ui,
        "Overview",
        "This device and what it is doing right now.",
    );
    if let Some(st) = &s.status {
        card(ui, |ui| {
            ui.label(RichText::new(&st.device_name).size(18.0).strong());
            ui.label(RichText::new(format!("{} · Noosync {}", st.platform, st.version)).weak());
            ui.add_space(4.0);
            egui::Grid::new("ov-grid")
                .num_columns(2)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Device ID");
                    ui.monospace(group_id(&st.device_id));
                    ui.end_row();
                    ui.label("Listening");
                    ui.label(format!("UDP {}", st.port));
                    ui.end_row();
                    ui.label("Discovery");
                    ui.label(if st.discovery_enabled {
                        "mDNS on"
                    } else {
                        "off"
                    });
                    ui.end_row();
                    ui.label("Downloads");
                    ui.label(st.download_dir.display().to_string());
                    ui.end_row();
                });
        });
    }
    ui.add_space(8.0);
    let paired = s.devices.iter().filter(|d| d.trusted).count();
    let online = s
        .devices
        .iter()
        .filter(|d| d.trusted && (d.connected || d.discovered))
        .count();
    let nearby = s
        .devices
        .iter()
        .filter(|d| !d.trusted && d.discovered)
        .count();
    let active = s.transfers.iter().filter(|t| !t.is_finished()).count();
    ui.columns(4, |cols| {
        stat(&mut cols[0], "Paired devices", &paired.to_string());
        stat(&mut cols[1], "Online now", &online.to_string());
        stat(&mut cols[2], "Nearby, unpaired", &nearby.to_string());
        stat(&mut cols[3], "Active transfers", &active.to_string());
    });
    ui.add_space(8.0);
    ui.label(RichText::new("Recent transfers").strong());
    if s.transfers.is_empty() {
        empty_state(
            ui,
            "No transfers yet",
            "Pair a device, then drop files onto this window.",
        );
    } else {
        for t in s.transfers.iter().take(5) {
            transfer_row(ui, t, backend, ui_state);
        }
    }
}

fn stat(ui: &mut egui::Ui, label: &str, value: &str) {
    card(ui, |ui| {
        ui.label(RichText::new(value).size(24.0).strong());
        ui.label(RichText::new(label).weak());
    });
}

fn group_id(id: &str) -> String {
    id.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn devices(ui: &mut egui::Ui, s: &State, backend: &Backend, ui_state: &mut UiState) {
    section_title(
        ui,
        "Devices",
        "Devices on your network are never trusted automatically: pair them and compare the code on both screens.",
    );
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Connect manually");
            let edit = egui::TextEdit::singleline(&mut ui_state.manual_addr)
                .hint_text("192.168.1.20:47820")
                .desired_width(220.0);
            let resp = ui.add(edit);
            let go = ui
                .add_enabled(
                    !s.busy && !ui_state.manual_addr.trim().is_empty(),
                    egui::Button::new("Pair"),
                )
                .clicked()
                || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if go && !ui_state.manual_addr.trim().is_empty() {
                backend.send(Command::Pair(PeerTarget::Address {
                    addr: ui_state.manual_addr.trim().to_string(),
                }));
            }
            if s.busy {
                ui.spinner();
            }
        });
    });
    ui.add_space(6.0);
    if s.devices.is_empty() {
        empty_state(
            ui,
            "No devices found yet",
            "Start Noosync on another computer on this network, or connect manually above.",
        );
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for d in &s.devices {
                device_card(ui, d, backend, ui_state);
            }
        });
}

fn device_card(ui: &mut egui::Ui, d: &DeviceEntry, backend: &Backend, ui_state: &mut UiState) {
    let selected = ui_state.selected_device.as_deref() == Some(d.device_id.as_str());
    let scope = ui.scope(|ui| device_card_body(ui, d, backend, ui_state, selected));
    if d.trusted {
        let rect = scope.response.rect;
        ui_state
            .drop_targets
            .push((rect, d.device_id.clone(), d.name.clone()));
        let (files_hovering, pointer) =
            ui.input(|i| (!i.raw.hovered_files.is_empty(), i.pointer.latest_pos()));
        if files_hovering && pointer.is_some_and(|p| rect.contains(p)) {
            ui.painter().rect_stroke(
                rect,
                8.0,
                egui::Stroke::new(2.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
        }
    }
    ui.add_space(4.0);
}

fn device_card_body(
    ui: &mut egui::Ui,
    d: &DeviceEntry,
    backend: &Backend,
    ui_state: &mut UiState,
    selected: bool,
) {
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                let title = ui.add(
                    egui::Button::selectable(selected, RichText::new(&d.name).size(16.0).strong())
                        .frame(false),
                );
                if title.clicked() {
                    ui_state.selected_device = if selected {
                        None
                    } else {
                        Some(d.device_id.clone())
                    };
                }
                let (c, label) = device_state(d);
                status_dot(ui, c, label);
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        &d.device_id[..8],
                        d.addresses.first().cloned().unwrap_or_default()
                    ))
                    .weak()
                    .monospace(),
                );
                if let Some(rtt) = d.rtt_ms {
                    ui.label(RichText::new(format!("RTT {rtt:.1} ms")).weak());
                } else if let Some(ts) = d.last_seen {
                    ui.label(RichText::new(format!("Last seen {}", ago(ts))).weak());
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if d.trusted {
                    if ui
                        .button("Revoke")
                        .on_hover_text("Remove trust; the device must pair again.")
                        .clicked()
                    {
                        backend.send(Command::Revoke(d.device_id.clone()));
                    }
                    if ui.button("Ping").clicked() {
                        backend.send(Command::Ping(d.device_id.clone()));
                    }
                    if ui.button("Send folder…").clicked() {
                        backend.send(Command::PickAndSend {
                            device_id: d.device_id.clone(),
                            folder: true,
                        });
                    }
                    if ui.button("Send files…").clicked() {
                        backend.send(Command::PickAndSend {
                            device_id: d.device_id.clone(),
                            folder: false,
                        });
                    }
                    let mut auto = d.auto_accept;
                    if ui
                        .checkbox(&mut auto, "Auto-accept")
                        .on_hover_text("Accept files from this device without asking.")
                        .changed()
                    {
                        backend.send(Command::AutoAccept {
                            device_id: d.device_id.clone(),
                            enabled: auto,
                        });
                    }
                } else if ui.button("Pair…").clicked() {
                    backend.send(Command::Pair(PeerTarget::Device {
                        device_id: d.device_id.clone(),
                    }));
                }
            });
        });
        if d.trusted && !d.capabilities.is_empty() {
            ui.label(
                RichText::new(format!("Permissions: {}", d.capabilities.join(", ")))
                    .small()
                    .weak(),
            );
        }
    });
}

pub fn transfers(ui: &mut egui::Ui, s: &State, backend: &Backend, ui_state: &mut UiState) {
    section_title(
        ui,
        "File transfer",
        "Drop files or folders onto this window to send them to the selected device.",
    );
    let trusted: Vec<&DeviceEntry> = s.devices.iter().filter(|d| d.trusted).collect();
    if let [only] = trusted.as_slice() {
        if ui_state.selected_device.is_none() {
            ui_state.selected_device = Some(only.device_id.clone());
        }
    }
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Send to");
            let current = ui_state
                .selected_device
                .as_ref()
                .and_then(|id| trusted.iter().find(|d| &d.device_id == id))
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "Choose a paired device".into());
            egui::ComboBox::from_id_salt("send-to")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for d in &trusted {
                        ui.selectable_value(
                            &mut ui_state.selected_device,
                            Some(d.device_id.clone()),
                            &d.name,
                        );
                    }
                });
            let target = ui_state
                .selected_device
                .clone()
                .filter(|id| trusted.iter().any(|d| &d.device_id == id));
            if ui
                .add_enabled(target.is_some(), egui::Button::new("Files…"))
                .clicked()
            {
                if let Some(id) = target.clone() {
                    backend.send(Command::PickAndSend {
                        device_id: id,
                        folder: false,
                    });
                }
            }
            if ui
                .add_enabled(target.is_some(), egui::Button::new("Folder…"))
                .clicked()
            {
                if let Some(id) = target {
                    backend.send(Command::PickAndSend {
                        device_id: id,
                        folder: true,
                    });
                }
            }
        });
        if trusted.is_empty() {
            ui.label(RichText::new("No paired devices yet — pair one on the Devices page.").weak());
        }
    });
    ui.add_space(6.0);
    if s.transfers.is_empty() {
        empty_state(
            ui,
            "No transfers yet",
            "Transfers you send or receive appear here with live progress.",
        );
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for t in &s.transfers {
                transfer_row(ui, t, backend, ui_state);
            }
        });
}

fn transfer_row(ui: &mut egui::Ui, t: &TransferInfo, backend: &Backend, _ui_state: &mut UiState) {
    card(ui, |ui| {
        ui.horizontal(|ui| {
            let arrow = if t.direction == "outgoing" {
                "Sent to"
            } else {
                "Received from"
            };
            ui.label(RichText::new(format!("{arrow} {}", t.peer_name)).strong());
            ui.label(RichText::new(&t.location).weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let live = !t.is_finished();
                if live
                    && t.direction == "outgoing"
                    && t.status != "paused"
                    && ui.button("Pause").clicked()
                {
                    backend.send(Command::Pause(t.id.clone()));
                }
                if t.direction == "outgoing"
                    && matches!(t.status.as_str(), "paused" | "failed")
                    && ui.button("Resume").clicked()
                {
                    backend.send(Command::Resume(t.id.clone()));
                }
                if live && ui.button("Cancel").clicked() {
                    backend.send(Command::Cancel(t.id.clone()));
                }
                status_dot(
                    ui,
                    transfer_status_color(&t.status),
                    human_status(&t.status),
                );
            });
        });
        let frac = if t.total_bytes == 0 {
            if t.status == "completed" { 1.0 } else { 0.0 }
        } else {
            (t.done_bytes as f64 / t.total_bytes as f64) as f32
        };
        let mut detail = format!(
            "{} of {} · {} file(s)",
            format_bytes(t.done_bytes),
            format_bytes(t.total_bytes),
            t.file_count
        );
        if t.bytes_per_sec > 0.0 && !t.is_finished() {
            detail.push_str(&format!(" · {}/s", format_bytes(t.bytes_per_sec as u64)));
            let remaining = t.total_bytes.saturating_sub(t.done_bytes) as f64 / t.bytes_per_sec;
            detail.push_str(&format!(" · {} left", eta(remaining)));
        }
        ui.add(
            egui::ProgressBar::new(frac)
                .desired_height(8.0)
                .fill(transfer_status_color(&t.status)),
        );
        ui.horizontal(|ui| {
            ui.label(RichText::new(detail).small().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(ago(t.updated_at)).small().weak());
            });
        });
        if let Some(e) = &t.error {
            ui.label(
                RichText::new(e)
                    .small()
                    .color(transfer_status_color(&t.status)),
            );
        }
    });
    ui.add_space(4.0);
}

fn eta(secs: f64) -> String {
    let s = secs.round() as u64;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

pub fn security(ui: &mut egui::Ui, s: &State, backend: &Backend, ui_state: &mut UiState) {
    section_title(
        ui,
        "Security",
        "Identity, permissions and the audit trail of this device.",
    );
    if let Some(st) = &s.status {
        card(ui, |ui| {
            ui.label(RichText::new("This device's identity").strong());
            ui.monospace(group_id(&st.device_id));
            ui.label(
                RichText::new(
                    "Derived from this device's certificate (BLAKE3). Peers pin it at pairing time; \
                     connections are mutually authenticated and encrypted with TLS 1.3 over QUIC.",
                )
                .weak(),
            );
        });
    }
    ui.add_space(6.0);
    card(ui, |ui| {
        ui.label(RichText::new("Permissions").strong());
        ui.label(
            "Pairing grants TRANSFER only. Input, clipboard, screen, remote control and the other \
             capabilities are separate and are not implemented in this version.",
        );
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Audit log").strong());
        if ui.button("Refresh").clicked() || !ui_state.audit_loaded {
            ui_state.audit_loaded = true;
            backend.send(Command::LoadAudit);
        }
    });
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            egui::Grid::new("audit")
                .striped(true)
                .num_columns(4)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    for e in &s.audit {
                        ui.label(RichText::new(ago(e.ts)).weak());
                        ui.monospace(e.device.as_deref().map_or("-", |d| &d[..8.min(d.len())]));
                        ui.label(&e.event);
                        ui.label(RichText::new(&e.detail).weak());
                        ui.end_row();
                    }
                });
        });
}

pub fn settings(ui: &mut egui::Ui, s: &State, backend: &Backend, ui_state: &mut UiState) {
    section_title(ui, "Settings", "");
    let Some(st) = &s.status else { return };
    if ui_state.name_edit.is_none() {
        ui_state.name_edit = Some(st.device_name.clone());
        ui_state.rate_edit = (st.max_bytes_per_sec / 1024).to_string();
        ui_state.max_file_edit = (st.max_file_size >> 20).to_string();
        ui_state.blocked_edit = st.blocked_extensions.join(" ");
    }
    card(ui, |ui| {
        egui::Grid::new("settings")
            .num_columns(2)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label("Device name");
                ui.horizontal(|ui| {
                    if let Some(name) = ui_state.name_edit.as_mut() {
                        ui.add(egui::TextEdit::singleline(name).desired_width(240.0));
                        if ui.button("Save").clicked() {
                            backend.send(Command::Settings(SettingsUpdate {
                                device_name: Some(name.clone()),
                                ..Default::default()
                            }));
                        }
                    }
                });
                ui.end_row();
                ui.label("Download folder");
                ui.horizontal(|ui| {
                    ui.label(st.download_dir.display().to_string());
                    if ui.button("Change…").clicked() {
                        backend.send(Command::PickDownloadDir);
                    }
                });
                ui.end_row();
                ui.label("Upload limit");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut ui_state.rate_edit).desired_width(80.0));
                    ui.label("KiB/s (0 = unlimited)");
                    if ui.button("Apply").clicked() {
                        match ui_state.rate_edit.trim().parse::<u64>() {
                            Ok(k) => backend.send(Command::Settings(SettingsUpdate {
                                max_bytes_per_sec: Some(k * 1024),
                                ..Default::default()
                            })),
                            Err(_) => {
                                ui_state.rate_edit = (st.max_bytes_per_sec / 1024).to_string()
                            }
                        }
                    }
                });
                ui.end_row();
                ui.label("Largest incoming file");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut ui_state.max_file_edit).desired_width(80.0),
                    );
                    ui.label("MiB (0 = no limit)");
                    if ui.button("Apply").clicked() {
                        match ui_state.max_file_edit.trim().parse::<u64>() {
                            Ok(m) => backend.send(Command::Settings(SettingsUpdate {
                                max_file_size: Some(m.saturating_mul(1 << 20)),
                                ..Default::default()
                            })),
                            Err(_) => ui_state.max_file_edit = (st.max_file_size >> 20).to_string(),
                        }
                    }
                });
                ui.end_row();
                ui.label("Refused file types");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut ui_state.blocked_edit)
                            .hint_text("exe bat msi")
                            .desired_width(200.0),
                    );
                    if ui.button("Apply").clicked() {
                        let list = ui_state
                            .blocked_edit
                            .split([' ', ',', ';'])
                            .filter(|e| !e.is_empty())
                            .map(str::to_string)
                            .collect();
                        backend.send(Command::Settings(SettingsUpdate {
                            blocked_extensions: Some(list),
                            ..Default::default()
                        }));
                    }
                });
                ui.end_row();
                ui.label("Appearance");
                ui.horizontal(|ui| {
                    let mut pref = ui.ctx().options(|o| o.theme_preference);
                    ui.selectable_value(&mut pref, egui::ThemePreference::System, "System");
                    ui.selectable_value(&mut pref, egui::ThemePreference::Dark, "Dark");
                    ui.selectable_value(&mut pref, egui::ThemePreference::Light, "Light");
                    ui.ctx().set_theme(pref);
                });
                ui.end_row();
            });
    });
}
