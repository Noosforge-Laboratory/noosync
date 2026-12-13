//! Screens. Each renders only data reported by the agent.

use eframe::egui::{self, RichText};
use noosync_core::util::format_bytes;
use noosync_ipc::{DeviceEntry, PeerTarget, PolicyInfo, SettingsUpdate, TransferInfo};

use crate::app::UiState;
use crate::backend::{Backend, Command, State};
use crate::components::{
    ago, card, empty_state, human_status, section_title, status_dot, transfer_status_color,
};
use crate::theme;

fn policy_of(s: &State) -> Option<&PolicyInfo> {
    s.status.as_ref().and_then(|st| st.policy.as_ref())
}

const LOCKED: &str = "Locked by your organisation's policy.";

/// "Managed by your organisation" and the rules in force, when an
/// administrator installed a policy file on this computer.
fn policy_banner(ui: &mut egui::Ui, s: &State) {
    let Some(p) = policy_of(s) else { return };
    card(ui, |ui| {
        let by = if p.organization.is_empty() {
            "your organisation".to_string()
        } else {
            p.organization.clone()
        };
        ui.label(
            RichText::new(format!("Managed by {by}"))
                .strong()
                .color(theme::WARN),
        );
        ui.label(RichText::new(p.rules.join(" · ")).small().weak())
            .on_hover_text(format!("Policy file: {}", p.path.display()));
    });
    ui.add_space(8.0);
}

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
    policy_banner(ui, s);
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
            ui_state.audio_listening = s
                .audio
                .as_ref()
                .map(|a| a.listening.iter().map(|l| l.device_id.clone()).collect())
                .unwrap_or_default();
            let policy = policy_of(s);
            for d in &s.devices {
                let old_copy_of = older_copy_of(d, &s.devices);
                device_card(ui, d, old_copy_of, policy, backend, ui_state);
            }
        });
}

/// Host part of `ip:port` (also `[v6]:port`).
fn host_of(addr: &str) -> &str {
    addr.rsplit_once(':')
        .map_or(addr, |(h, _)| h)
        .trim_matches(['[', ']'])
}

/// An offline device seen at the same host as an online one is most likely
/// an older identity of that computer (reinstalled, or a test agent).
fn older_copy_of<'a>(d: &DeviceEntry, all: &'a [DeviceEntry]) -> Option<&'a str> {
    if d.connected || d.discovered {
        return None;
    }
    let hosts: Vec<&str> = d.addresses.iter().map(|a| host_of(a)).collect();
    all.iter()
        .filter(|o| o.device_id != d.device_id && (o.connected || o.discovered))
        .find(|o| o.addresses.iter().any(|a| hosts.contains(&host_of(a))))
        .map(|o| o.name.as_str())
}

fn device_card(
    ui: &mut egui::Ui,
    d: &DeviceEntry,
    old_copy_of: Option<&str>,
    policy: Option<&PolicyInfo>,
    backend: &Backend,
    ui_state: &mut UiState,
) {
    let selected = ui_state.selected_device.as_deref() == Some(d.device_id.as_str());
    let scope =
        ui.scope(|ui| device_card_body(ui, d, old_copy_of, policy, backend, ui_state, selected));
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
    old_copy_of: Option<&str>,
    policy: Option<&PolicyInfo>,
    backend: &Backend,
    ui_state: &mut UiState,
    selected: bool,
) {
    let approval_locked = policy.is_some_and(|p| p.require_transfer_approval);
    let own_locked = policy.is_some_and(|p| p.forbid_own_device);
    card(ui, |ui| {
        // Name and state on the left, "my device" switches on the right.
        ui.horizontal(|ui| {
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
            if !d.platform.is_empty() {
                ui.label(RichText::new(&d.platform).weak().small());
            }
            if d.trusted {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut auto = d.auto_accept;
                    if ui
                        .add_enabled(
                            !approval_locked,
                            egui::Checkbox::new(&mut auto, "Auto-accept files"),
                        )
                        .on_hover_text("Accept files from this device without asking.")
                        .on_disabled_hover_text(LOCKED)
                        .changed()
                    {
                        backend.send(Command::AutoAccept {
                            device_id: d.device_id.clone(),
                            enabled: auto,
                        });
                    }
                    let mut own = d.own_device;
                    if ui
                        .add_enabled(!own_locked, egui::Checkbox::new(&mut own, "My device"))
                        .on_disabled_hover_text(LOCKED)
                        .on_hover_text(
                            "This is my own device: allow everything (mouse & keyboard, clipboard, \
                             files, screen, control, sound) and never ask.",
                        )
                        .changed()
                    {
                        backend.send(Command::OwnDevice {
                            device_id: d.device_id.clone(),
                            enabled: own,
                        });
                    }
                });
            }
        });
        // Identity, address and latency.
        let mut info = vec![d.device_id.chars().take(8).collect::<String>()];
        if d.alias.is_some() {
            // `name` shows the alias; say what the device calls itself.
            if let Some(own) = d.reported_name.as_deref() {
                info.push(format!("calls itself {own}"));
            }
        }
        if let Some(a) = d.addresses.first() {
            info.push(a.clone());
        }
        if let Some(rtt) = d.rtt_ms {
            info.push(format!("RTT {rtt:.1} ms"));
        } else if let Some(ts) = d.last_seen {
            info.push(format!("last seen {}", ago(ts)));
        }
        ui.label(RichText::new(info.join(" · ")).weak().monospace());
        if let Some(other) = old_copy_of {
            ui.label(
                RichText::new(format!(
                    "Offline, at the same address as {other}: probably an older copy of it. Revoke to remove it."
                ))
                .color(theme::WARN),
            );
        }

        if !d.trusted {
            ui.add_space(4.0);
            if ui.button("Pair…").clicked() {
                backend.send(Command::Pair(PeerTarget::Device {
                    device_id: d.device_id.clone(),
                }));
            }
            return;
        }

        // Actions, wrapped to the card's width.
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Send files…").clicked() {
                backend.send(Command::PickAndSend {
                    device_id: d.device_id.clone(),
                    folder: false,
                });
            }
            if ui.button("Send folder…").clicked() {
                backend.send(Command::PickAndSend {
                    device_id: d.device_id.clone(),
                    folder: true,
                });
            }
            if ui
                .button("Rename…")
                .on_hover_text("Give this device a name of your own, shown only on this computer.")
                .clicked()
            {
                ui_state.alias_edit = Some((d.device_id.clone(), d.name.clone()));
            }
            if ui
                .button("Send link…")
                .on_hover_text("Offer a web link (e.g. a browser tab) to this device.")
                .clicked()
            {
                ui_state.link_edit = Some((d.device_id.clone(), String::new()));
            }
            if ui
                .button("View screen…")
                .on_hover_text("Watch its screen in a window (it must allow you).")
                .clicked()
            {
                ui_state.open_viewer = Some((d.device_id.clone(), d.name.clone(), false));
            }
            if ui
                .button("Control…")
                .on_hover_text(
                    "Open its screen in a window and use it with this mouse and keyboard (it must allow you).",
                )
                .clicked()
            {
                ui_state.open_viewer = Some((d.device_id.clone(), d.name.clone(), true));
            }
            let listening = ui_state.audio_listening.contains(&d.device_id);
            if ui
                .button(if listening {
                    "Stop its sound"
                } else {
                    "Play its sound here"
                })
                .on_hover_text(
                    "Play this device's speaker output on this computer (it must allow \"Hear my sound\").",
                )
                .clicked()
            {
                backend.send(Command::AudioListen {
                    device_id: d.device_id.clone(),
                    on: !listening,
                });
            }
            if ui.button("Ping").clicked() {
                backend.send(Command::Ping(d.device_id.clone()));
            }
            ui.add_space(12.0);
            if ui
                .button(RichText::new("Revoke").color(theme::ERR))
                .on_hover_text("Remove trust; the device must pair again.")
                .clicked()
            {
                backend.send(Command::Revoke(d.device_id.clone()));
            }
        });
        if let Some((id, text)) = ui_state.alias_edit.as_mut()
            && *id == d.device_id
        {
            let mut close = false;
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text(d.alias.as_ref().map_or(d.name.as_str(), |_| "name"))
                        .desired_width(240.0),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("Save").clicked() || enter {
                    backend.send(Command::SetAlias {
                        device_id: d.device_id.clone(),
                        alias: Some(text.trim().to_string()).filter(|t| !t.is_empty()),
                    });
                    close = true;
                }
                if d.alias.is_some()
                    && ui
                        .button("Use its own name")
                        .on_hover_text("Forget the name given here.")
                        .clicked()
                {
                    backend.send(Command::SetAlias {
                        device_id: d.device_id.clone(),
                        alias: None,
                    });
                    close = true;
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            if close {
                ui_state.alias_edit = None;
            }
        }
        if let Some((id, text)) = ui_state.link_edit.as_mut()
            && *id == d.device_id
        {
            let mut close = false;
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text("https://…")
                        .desired_width(360.0),
                );
                let ok = text.starts_with("http://") || text.starts_with("https://");
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.add_enabled(ok, egui::Button::new("Send")).clicked() || (ok && enter) {
                    backend.send(Command::SendLink {
                        device_id: d.device_id.clone(),
                        url: text.trim().to_string(),
                    });
                    close = true;
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            if close {
                ui_state.link_edit = None;
            }
        }

        // What this device may do here, wrapped as well.
        ui.add_space(6.0);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("This device may:").small().weak());
            for (cap, label, help) in [
                (
                    "TRANSFER",
                    "Send files",
                    "Offer files to this computer (you still accept each transfer unless auto-accept is on).",
                ),
                (
                    "INPUT",
                    "Control mouse & keyboard",
                    "Let this device move the pointer and type on this computer when its user crosses the screen edge.",
                ),
                (
                    "CLIPBOARD",
                    "Share clipboard",
                    "Exchange copied text, pictures and files with this device while input sharing is linked.",
                ),
                (
                    "SCREEN",
                    "View my screen",
                    "Let this device watch this screen. You are asked before each session unless it is your own device.",
                ),
                (
                    "REMOTE",
                    "Control my screen",
                    "While viewing, let this device use this computer's mouse and keyboard.",
                ),
                (
                    "AUDIO",
                    "Hear my sound",
                    "Let this device play what this computer plays (its speaker output).",
                ),
            ] {
                let denied = policy.is_some_and(|p| p.deny_capabilities.iter().any(|c| c == cap));
                permission_toggle(ui, d, backend, cap, label, help, denied);
            }
        });
    });
}

fn permission_toggle(
    ui: &mut egui::Ui,
    d: &DeviceEntry,
    backend: &Backend,
    cap: &str,
    label: &str,
    help: &str,
    denied: bool,
) {
    let mut on = d.capabilities.iter().any(|c| c == cap);
    if ui
        .add_enabled(!denied, egui::Checkbox::new(&mut on, label))
        .on_hover_text(help)
        .on_disabled_hover_text(LOCKED)
        .changed()
    {
        backend.send(Command::SetCapability {
            device_id: d.device_id.clone(),
            capability: cap.to_string(),
            on,
        });
    }
}

pub fn workspace(ui: &mut egui::Ui, s: &State, backend: &Backend, ui_state: &mut UiState) {
    section_title(
        ui,
        "Workspace",
        "Mouse, keyboard and clipboard shared between your devices.",
    );
    policy_banner(ui, s);
    let kvm_locked = policy_of(s).is_some_and(|p| p.kvm_locked);
    let clip_locked =
        policy_of(s).is_some_and(|p| p.deny_capabilities.iter().any(|c| c == "CLIPBOARD"));
    let Some(k) = &s.kvm else {
        empty_state(ui, "Loading…", "");
        return;
    };
    let name_of = |id: &str| {
        s.devices
            .iter()
            .find(|d| d.device_id == id)
            .map_or_else(|| id.chars().take(8).collect(), |d| d.name.clone())
    };
    if !k.supported {
        card(ui, |ui| {
            ui.label(RichText::new("Input sharing is not available here yet").strong());
            ui.label(
                RichText::new(format!(
                    "No input backend for this system ({}). Other devices can still be paired and receive files.",
                    k.backend
                ))
                .weak(),
            );
        });
        return;
    }

    // ------------------------------------------------------------ status
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let mut on = k.enabled;
            if ui
                .add_enabled(
                    !kvm_locked,
                    egui::Checkbox::new(
                        &mut on,
                        RichText::new("Share mouse and keyboard").strong(),
                    ),
                )
                .on_disabled_hover_text(LOCKED)
                .changed()
            {
                backend.send(Command::Kvm {
                    enabled: Some(on),
                    place: None,
                    unplace: None,
                    clipboard: None,
                    pointer: None,
                });
            }
            ui.add_space(12.0);
            let mut clip = k.clipboard;
            if ui
                .add_enabled(
                    !clip_locked,
                    egui::Checkbox::new(&mut clip, "Sync clipboard (text, pictures, files)"),
                )
                .on_hover_text("With devices that have the clipboard permission.")
                .on_disabled_hover_text(LOCKED)
                .changed()
            {
                backend.send(Command::Kvm {
                    enabled: None,
                    place: None,
                    unplace: None,
                    clipboard: Some(clip),
                    pointer: None,
                });
            }
        });
        let (color, text) = match k.state.as_str() {
            "armed" => (
                theme::OK,
                "Ready: move the pointer past an edge with a device.".to_string(),
            ),
            "controlling" => (
                theme::ACCENT,
                format!(
                    "Controlling {}. Move back across the edge, or press Ctrl+Alt+Shift+Esc.",
                    k.controlling.as_deref().map(name_of).unwrap_or_default()
                ),
            ),
            "starting" => (
                theme::WARN,
                "Starting… If the system asks to allow input capture, answer that dialog."
                    .to_string(),
            ),
            "error" => (theme::ERR, "Stopped because of a problem.".to_string()),
            _ if kvm_locked => (
                egui::Color32::GRAY,
                "Off: your organisation's policy does not allow sharing mouse and keyboard."
                    .to_string(),
            ),
            _ if k.neighbors.is_empty() => (
                egui::Color32::GRAY,
                "Off. Place a device next to this screen first.".to_string(),
            ),
            _ => (egui::Color32::GRAY, "Off.".to_string()),
        };
        status_dot(ui, color, &text);
        if let Some(m) = &k.message {
            ui.label(RichText::new(m).color(theme::WARN));
        }
        if let (Some(p50), Some(p95)) = (k.rtt_p50_ms, k.rtt_p95_ms) {
            ui.label(
                RichText::new(format!(
                    "Input round trip: p50 {p50:.1} ms · p95 {p95:.1} ms ({} samples)",
                    k.rtt_samples
                ))
                .weak(),
            );
        }
    });
    ui.add_space(8.0);

    // ------------------------------------------------------- connections
    let paired: Vec<&DeviceEntry> = s.devices.iter().filter(|d| d.trusted).collect();
    card(ui, |ui| {
        ui.label(RichText::new("Connections").strong());
        ui.label(
            RichText::new(
                "Each device can drive this one and be driven by it at the same time, from any side.",
            )
            .weak(),
        );
        ui.add_space(6.0);
        if paired.is_empty() {
            ui.label(RichText::new("No paired devices yet: pair one under Devices.").weak());
            return;
        }
        egui::Grid::new("ws-connections")
            .num_columns(5)
            .striped(true)
            .spacing([18.0, 8.0])
            .min_col_width(60.0)
            .show(ui, |ui| {
                for h in [
                    "Device",
                    "Position",
                    "This drives it",
                    "It drives this",
                    "Clipboard",
                ] {
                    ui.label(RichText::new(h).weak().small());
                }
                ui.end_row();
                for d in &paired {
                    connection_row(ui, k, d, backend);
                    ui.end_row();
                }
            });
        ui.add_space(6.0);
        match &k.clipboard_last {
            Some(a) => {
                let who = a.device_id.as_deref().map(name_of);
                let line = match (a.direction.as_str(), who) {
                    ("received", Some(w)) => format!("Received {} from {w}", a.what),
                    ("refused", Some(w)) => {
                        format!("Did not take {} from {w} (not allowed or too big)", a.what)
                    }
                    ("not_sent", _) => format!("Copied {}, but no device is linked", a.what),
                    _ => format!("Sent {} to the linked devices", a.what),
                };
                ui.label(RichText::new(format!("Last clipboard: {line} · {}", ago(a.at))).weak());
            }
            None => {
                ui.label(
                    RichText::new("Last clipboard: nothing yet since the agent started.").weak(),
                );
            }
        }
        if k.clipboard && k.clipboard_peers.is_empty() {
            ui.label(
                RichText::new(
                    "The clipboard is not syncing with any device now. It travels on the mouse and keyboard link: \
                     turn on \"Share mouse and keyboard\" and place the device, on this computer or on the other one.",
                )
                .color(theme::WARN),
            );
        }
    });
    ui.add_space(8.0);

    // ------------------------------------------------------------ layout
    card(ui, |ui| {
        ui.label(RichText::new("Layout").strong());
        ui.label(
            RichText::new(
                "Drag devices onto any edge of this computer. A device can take part of an edge, so several fit on one side.",
            )
            .weak(),
        );
        ui.add_space(6.0);
        crate::layout_editor::layout_editor(ui, k, &paired, backend, &mut ui_state.layout_drag);
    });
    ui.add_space(8.0);

    // ----------------------------------------------------------- pointer
    card(ui, |ui| {
        ui.label(RichText::new("Pointer on other devices").strong());
        let mut speed = k.pointer_speed;
        let mut scroll = k.scroll_speed;
        let mut invert = k.invert_scroll;
        let mut changed = false;
        egui::Grid::new("kvm-pointer")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label("Pointer speed");
                changed |= ui
                    .add(
                        egui::Slider::new(&mut speed, 0.25..=4.0)
                            .logarithmic(true)
                            .suffix("×"),
                    )
                    .drag_stopped();
                ui.end_row();
                ui.label("Scroll speed");
                changed |= ui
                    .add(
                        egui::Slider::new(&mut scroll, 0.25..=4.0)
                            .logarithmic(true)
                            .suffix("×"),
                    )
                    .drag_stopped();
                ui.end_row();
                ui.label("");
                changed |= ui
                    .checkbox(&mut invert, "Reverse scrolling (natural)")
                    .changed();
                ui.end_row();
            });
        if changed {
            backend.send(Command::Kvm {
                enabled: None,
                place: None,
                unplace: None,
                clipboard: None,
                pointer: Some(noosync_ipc::PointerSettings {
                    speed: Some(speed),
                    scroll_speed: Some(scroll),
                    invert_scroll: Some(invert),
                }),
            });
        }
    });
    ui.add_space(8.0);
    card(ui, |ui| {
        ui.label(RichText::new("How it works").strong());
        for line in [
            "To drive another device, place it on an edge here. To be driven, tick \"It drives this\" for that device (own devices have it already).",
            "Several devices can drive this one at once, for example one on the left and one on the right.",
            "Your system may ask once for permission to capture or send input.",
            "Ctrl+Alt+Shift+Esc always brings the pointer back to this computer.",
            "If a connection drops, every key and button it held here is released.",
        ] {
            ui.label(RichText::new(format!("• {line}")).weak());
        }
    });
}

/// One row of the connections table.
fn connection_row(ui: &mut egui::Ui, k: &noosync_ipc::KvmInfo, d: &DeviceEntry, backend: &Backend) {
    let online = d.connected || d.discovered;
    // Device.
    ui.horizontal(|ui| {
        status_dot(
            ui,
            if online {
                theme::OK
            } else {
                egui::Color32::GRAY
            },
            &d.name,
        );
        if !d.platform.is_empty() {
            ui.label(RichText::new(&d.platform).weak().small());
        }
    });
    // Where it sits around this screen.
    let placed = k.neighbors.iter().find(|n| n.device_id == d.device_id);
    match placed {
        Some(n) => {
            let edge = match n.edge.as_str() {
                "left" => "Left",
                "top" => "Top",
                "bottom" => "Bottom",
                _ => "Right",
            };
            if n.start <= 0.0 && n.end >= 1.0 {
                ui.label(format!("{edge} edge"));
            } else {
                ui.label(format!(
                    "{edge} {:.0}–{:.0}%",
                    n.start * 100.0,
                    n.end * 100.0
                ));
            }
        }
        None => {
            ui.label(RichText::new("not placed").weak());
        }
    }
    // This computer drives it.
    match placed {
        _ if k.controlling.as_deref() == Some(d.device_id.as_str()) => {
            status_dot(ui, theme::ACCENT, "driving now");
        }
        Some(n) if n.ready => {
            status_dot(ui, theme::OK, "ready");
        }
        Some(n) if !k.enabled => {
            let _ = n;
            status_dot(ui, egui::Color32::GRAY, "sharing off");
        }
        Some(n) => {
            let why = n.problem.clone().unwrap_or_else(|| "connecting…".into());
            status_dot(ui, theme::WARN, "not ready").on_hover_text(why);
        }
        None => {
            ui.label(RichText::new("—").weak());
        }
    }
    // It drives this computer.
    ui.horizontal(|ui| {
        let mut on = d.capabilities.iter().any(|c| c == "INPUT");
        if ui
            .checkbox(&mut on, "")
            .on_hover_text("Allow this device to use this computer's mouse and keyboard.")
            .changed()
        {
            backend.send(Command::SetCapability {
                device_id: d.device_id.clone(),
                capability: "INPUT".into(),
                on,
            });
        }
        if k.controlled_by.contains(&d.device_id) {
            status_dot(ui, theme::ACCENT, "linked");
        } else if on {
            ui.label(RichText::new("allowed").weak());
        } else {
            ui.label(RichText::new("blocked").weak());
        }
    });
    // Clipboard.
    ui.horizontal(|ui| {
        let mut on = d.capabilities.iter().any(|c| c == "CLIPBOARD");
        if ui
            .checkbox(&mut on, "")
            .on_hover_text("Share the clipboard with this device.")
            .changed()
        {
            backend.send(Command::SetCapability {
                device_id: d.device_id.clone(),
                capability: "CLIPBOARD".into(),
                on,
            });
        }
        if k.clipboard_peers.contains(&d.device_id) {
            status_dot(ui, theme::OK, "syncing");
        } else if !k.clipboard {
            ui.label(RichText::new("off").weak());
        } else if on {
            ui.label(RichText::new("no link").weak()).on_hover_text(
                "The clipboard travels on the mouse and keyboard link, which is not up.",
            );
        } else {
            ui.label(RichText::new("blocked").weak());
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
    if let [only] = trusted.as_slice()
        && ui_state.selected_device.is_none()
    {
        ui_state.selected_device = Some(only.device_id.clone());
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
                && let Some(id) = target.clone()
            {
                backend.send(Command::PickAndSend {
                    device_id: id,
                    folder: false,
                });
            }
            if ui
                .add_enabled(target.is_some(), egui::Button::new("Folder…"))
                .clicked()
                && let Some(id) = target
            {
                backend.send(Command::PickAndSend {
                    device_id: id,
                    folder: true,
                });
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

/// A transfer's location for display: copied files are named as such, other
/// paths shown by their last part (the full path is in the tooltip).
fn short_location(loc: &str) -> String {
    let parts: Vec<&str> = loc.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let n = parts.len();
    if n >= 2 && parts[n - 2] == "clipboard" || n >= 3 && parts[n - 3] == "clipboard" {
        return "copied files (clipboard)".into();
    }
    parts
        .last()
        .map_or_else(|| loc.to_string(), |p| (*p).to_string())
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
                // What remains, left of the status: the location, cut to fit.
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(short_location(&t.location)).weak())
                            .truncate(),
                    )
                    .on_hover_text(&t.location);
                });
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
    policy_banner(ui, s);
    let Some(st) = &s.status else { return };
    let policy = st.policy.as_ref();
    if ui_state.name_edit.is_none() {
        ui_state.name_edit = Some(st.device_name.clone());
        ui_state.rate_edit = (st.max_bytes_per_sec / 1024).to_string();
        ui_state.max_file_edit = (st.max_file_size >> 20).to_string();
        ui_state.blocked_edit = st.blocked_extensions.join(" ");
    }
    if let Some(r) = &s.remote {
        card(ui, |ui| {
            ui.label(RichText::new("Screen sharing (this computer as host)").strong());
            if !r.supported {
                ui.label(
                    RichText::new(format!(
                        "Sharing this screen is not available on this system yet ({}). \
                         You can still view and control other devices.",
                        r.backend
                    ))
                    .small()
                    .weak(),
                );
            }
            let mut ask = r.ask;
            let ask_locked = policy.is_some_and(|p| p.remote_ask_locked);
            if ui
                .add_enabled(!ask_locked, egui::Checkbox::new(&mut ask, "Ask me before every session"))
                .on_disabled_hover_text(LOCKED)
                .on_hover_text("Recommended. Off: devices with the \"View my screen\" permission connect directly.")
                .changed()
            {
                backend.send(Command::RemoteConfigure { ask: Some(ask), max_fps: None, bitrate_kbps: None });
            }
            ui.horizontal(|ui| {
                ui.label("Frame rate limit");
                for fps in [15u32, 30, 60] {
                    if ui
                        .selectable_label(r.max_fps == fps, format!("{fps} fps"))
                        .clicked()
                    {
                        backend.send(Command::RemoteConfigure {
                            ask: None,
                            max_fps: Some(fps),
                            bitrate_kbps: None,
                        });
                    }
                }
            });
            if cfg!(target_os = "linux")
                && ui
                    .button("Choose shared screens again…")
                    .on_hover_text("The system asks which screens to share at the next session (pick all of them to share every monitor).")
                    .clicked()
            {
                backend.send(Command::RemoteResetScreens);
            }
            ui.horizontal(|ui| {
                ui.label("Bandwidth limit");
                for (kbps, label) in [
                    (2000u32, "2 Mbit/s"),
                    (8000, "8 Mbit/s"),
                    (20000, "20 Mbit/s"),
                ] {
                    if ui.selectable_label(r.bitrate_kbps == kbps, label).clicked() {
                        backend.send(Command::RemoteConfigure {
                            ask: None,
                            max_fps: None,
                            bitrate_kbps: Some(kbps),
                        });
                    }
                }
            });
        });
        ui.add_space(12.0);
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
                    let locked = policy.is_some_and(|p| p.download_dir_locked);
                    if ui
                        .add_enabled(!locked, egui::Button::new("Change…"))
                        .on_disabled_hover_text(LOCKED)
                        .clicked()
                    {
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

#[cfg(test)]
mod older_copy_tests {
    use noosync_ipc::DeviceEntry;

    fn dev(id: &str, addr: &str, online: bool) -> DeviceEntry {
        DeviceEntry {
            device_id: id.into(),
            name: id.into(),
            trusted: true,
            discovered: online,
            connected: online,
            addresses: vec![addr.into()],
            platform: String::new(),
            version: String::new(),
            capabilities: vec![],
            auto_accept: false,
            own_device: false,
            last_seen: None,
            rtt_ms: None,
            alias: None,
            reported_name: None,
        }
    }

    #[test]
    fn offline_device_at_an_online_ones_host_is_flagged() {
        let all = vec![
            dev("new", "192.168.1.114:47820", true),
            dev("old", "192.168.1.114:33604", false),
            dev("other", "192.168.1.50:47820", false),
        ];
        assert_eq!(super::older_copy_of(&all[1], &all), Some("new"));
        assert_eq!(super::older_copy_of(&all[0], &all), None);
        assert_eq!(super::older_copy_of(&all[2], &all), None);
        assert_eq!(super::host_of("[fe80::1]:47820"), "fe80::1");
    }
}

#[cfg(test)]
mod short_location_tests {
    #[test]
    fn locations_are_shortened() {
        use super::short_location as f;
        assert_eq!(
            f(r"C:\Users\u\AppData\Local\Noosync\noosync\data\clipboard\3ec21b"),
            "copied files (clipboard)"
        );
        assert_eq!(
            f("/home/u/.local/share/noosync/clipboard/ab12/x.png"),
            "copied files (clipboard)"
        );
        assert_eq!(
            f(r"C:\Users\u\Downloads\Noosync\du-lieu.bin"),
            "du-lieu.bin"
        );
        assert_eq!(f("du-lieu.bin"), "du-lieu.bin");
    }
}
