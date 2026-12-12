//! Phase 0 feasibility spikes for GNOME Wayland (PRD §14).
//!
//! ```text
//! phase0 displays     # monitor layout via org.gnome.Mutter.DisplayConfig
//! phase0 wl-globals   # Wayland protocols offered by the compositor
//! phase0 inject       # RemoteDesktop portal: move the pointer, measure latency
//! phase0 clipboard    # Clipboard portal: read + write without window focus
//! phase0 capture      # InputCapture portal: capture input past the right edge
//! ```
//!
//! Safety: `capture` always releases the pointer after 5 s of capture, on
//! ESC, and the whole run ends after 60 s (closing the session releases
//! everything).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use ashpd::desktop::clipboard::{Clipboard, SetSelectionOptions};
use ashpd::desktop::input_capture::{
    Barrier, BarrierID, BarrierPosition, Capabilities, CreateSessionOptions, InputCapture,
    ReleaseOptions,
};
use ashpd::desktop::remote_desktop::{DeviceType, RemoteDesktop, SelectDevicesOptions};
use futures_util::StreamExt;
use reis::ei;
use reis::event::{DeviceCapability, EiEvent};
use zbus::zvariant::OwnedValue;

type Res<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[tokio::main]
async fn main() -> Res {
    match std::env::args().nth(1).as_deref() {
        Some("displays") => displays().await,
        Some("wl-globals") => wl_globals(),
        Some("inject") => inject().await,
        Some("clipboard") => clipboard().await,
        Some("capture") => {
            tokio::time::timeout(Duration::from_secs(180), capture())
                .await
                .unwrap_or_else(|_| {
                    println!("180 s limit reached; session closed");
                    Ok(())
                })
        }
        _ => Err("usage: phase0 displays|wl-globals|inject|clipboard|capture".into()),
    }
}

// ---------------------------------------------------------------- displays

type MonitorSpec = (String, String, String, String);
type Mode = (String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>);
type Monitor = (MonitorSpec, Vec<Mode>, HashMap<String, OwnedValue>);
type Logical = (i32, i32, f64, u32, bool, Vec<MonitorSpec>, HashMap<String, OwnedValue>);

async fn displays() -> Res {
    let t = Instant::now();
    let conn = zbus::Connection::session().await?;
    let reply = conn
        .call_method(
            Some("org.gnome.Mutter.DisplayConfig"),
            "/org/gnome/Mutter/DisplayConfig",
            Some("org.gnome.Mutter.DisplayConfig"),
            "GetCurrentState",
            &(),
        )
        .await?;
    let (serial, monitors, logical, props): (u32, Vec<Monitor>, Vec<Logical>, HashMap<String, OwnedValue>) =
        reply.body().deserialize()?;
    println!("serial {serial}, query took {:?}", t.elapsed());
    let layout_mode = props.get("layout-mode").and_then(|v| u32::try_from(v).ok());
    println!("layout-mode: {layout_mode:?} (1 = logical pixels, 2 = physical)");
    for ((connector, vendor, product, _serial), modes, mprops) in &monitors {
        let name = mprops
            .get("display-name")
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("?");
        let current = modes.iter().find(|m| {
            m.6.get("is-current")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false)
        });
        let builtin = mprops
            .get("is-builtin")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        match current {
            Some(m) => println!(
                "monitor {connector}: {name} ({vendor} {product}), {}x{} @ {:.2} Hz, builtin={builtin}",
                m.1, m.2, m.3
            ),
            None => println!("monitor {connector}: {name}, inactive"),
        }
    }
    for (x, y, scale, transform, primary, specs, _) in &logical {
        let names: Vec<&str> = specs.iter().map(|s| s.0.as_str()).collect();
        println!(
            "logical monitor {names:?}: position ({x}, {y}), scale {scale}, transform {transform}, primary={primary}"
        );
    }
    Ok(())
}

// -------------------------------------------------------------- wl-globals

struct Globals(Vec<(String, u32)>);

impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        _: &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_registry::Event::Global {
            interface, version, ..
        } = event
        {
            state.0.push((interface, version));
        }
    }
}

fn wl_globals() -> Res {
    let conn = wayland_client::Connection::connect_to_env()?;
    let mut queue = conn.new_event_queue();
    conn.display().get_registry(&queue.handle(), ());
    let mut g = Globals(Vec::new());
    queue.roundtrip(&mut g)?;
    g.0.sort();
    for (i, v) in &g.0 {
        println!("{i} v{v}");
    }
    println!("--- relevant for Noosync:");
    for want in [
        "ext_data_control_manager_v1",
        "zwlr_data_control_manager_v1",
        "zwp_primary_selection_device_manager_v1",
        "zwlr_virtual_pointer_manager_v1",
        "zwp_virtual_keyboard_manager_v1",
        "zwp_pointer_constraints_v1",
        "zwp_relative_pointer_manager_v1",
        "zxdg_output_manager_v1",
        "wl_data_device_manager",
    ] {
        let found = g.0.iter().find(|(i, _)| i == want);
        println!("{want}: {}", found.map_or("NOT offered".to_string(), |(_, v)| format!("v{v}")));
    }
    Ok(())
}

// ------------------------------------------------------------------ inject

async fn inject() -> Res {
    let rd = RemoteDesktop::new().await?;
    println!("RemoteDesktop portal v{}", rd.version());
    let session = rd.create_session(Default::default()).await?;
    rd.select_devices(
        &session,
        SelectDevicesOptions::default().set_devices(DeviceType::POINTER),
    )
    .await?;
    println!("asking for permission (a GNOME dialog should appear)...");
    let t = Instant::now();
    let started = rd.start(&session, None, Default::default()).await?.response()?;
    println!(
        "granted after {:?}; devices: {:?}",
        t.elapsed(),
        started.devices()
    );

    // Move the pointer along a 200 px square, 100 events at ~125 Hz.
    let mut lat = Vec::new();
    for (dx, dy) in [(8.0, 0.0), (0.0, 8.0), (-8.0, 0.0), (0.0, -8.0)] {
        for _ in 0..25 {
            let t = Instant::now();
            rd.notify_pointer_motion(&session, dx, dy, Default::default())
                .await?;
            lat.push(t.elapsed());
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    }
    lat.sort();
    let pct = |p: usize| lat[(lat.len() * p / 100).min(lat.len() - 1)];
    println!(
        "pointer moved in a square: {} NotifyPointerMotion calls, D-Bus round trip p50 {:?}, p95 {:?}, max {:?}",
        lat.len(),
        pct(50),
        pct(95),
        lat[lat.len() - 1]
    );
    session.close().await?;
    Ok(())
}

// --------------------------------------------------------------- clipboard

async fn clipboard() -> Res {
    let rd = RemoteDesktop::new().await?;
    let cb = Clipboard::new().await?;
    println!("Clipboard portal v{}", cb.version());
    let session = rd.create_session(Default::default()).await?;
    rd.select_devices(
        &session,
        SelectDevicesOptions::default().set_devices(DeviceType::KEYBOARD),
    )
    .await?;
    cb.request(&session, Default::default()).await?;
    println!("asking for permission (a GNOME dialog should appear)...");
    let started = rd.start(&session, None, Default::default()).await?.response()?;
    println!("clipboard enabled: {}", started.is_clipboard_enabled());
    if !started.is_clipboard_enabled() {
        return Err("clipboard access was not granted".into());
    }

    // 1. Read: wait for the user to copy something somewhere else.
    let mut owner = Box::pin(cb.receive_selection_owner_changed::<RemoteDesktop>().await?);
    println!("READ TEST: copy (Ctrl+C) some text in any other app within 45 s...");
    let changed = tokio::time::timeout(Duration::from_secs(45), owner.next()).await;
    match changed {
        Ok(Some((_, info))) => {
            println!(
                "selection owner changed: mime types {:?}, session is owner: {:?}",
                info.mime_types(),
                info.session_is_owner()
            );
            let t = Instant::now();
            let fd = cb.selection_read(&session, "text/plain;charset=utf-8").await?;
            let text = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::task::spawn_blocking(move || {
                    let mut s = String::new();
                    std::fs::File::from(std::os::fd::OwnedFd::from(fd)).read_to_string(&mut s).map(|_| s)
                }),
            )
            .await???;
            let preview: String = text.chars().take(60).collect();
            println!("read {} bytes in {:?}: {preview:?}", text.len(), t.elapsed());
        }
        _ => println!("no clipboard change within 45 s (read test skipped)"),
    }

    // 2. Write: become the clipboard owner and serve one paste.
    let payload = format!("Noosync clipboard test {}", std::process::id());
    let mut transfers = Box::pin(cb.receive_selection_transfer::<RemoteDesktop>().await?);
    cb.set_selection(
        &session,
        SetSelectionOptions::default().set_mime_types(&["text/plain;charset=utf-8", "text/plain"]),
    )
    .await?;
    println!("WRITE TEST: we now own the clipboard; checking with wl-paste...");
    // Serve every paste request for the rest of the test: GNOME itself may
    // read the new selection as soon as ownership changes.
    let mut served = 0u32;
    let serve = async {
        while let Some((_, mime, serial)) = transfers.next().await {
            let fd = cb.selection_write(&session, serial).await?;
            let data = payload.clone();
            tokio::task::spawn_blocking(move || {
                std::fs::File::from(std::os::fd::OwnedFd::from(fd)).write_all(data.as_bytes())
            })
            .await??;
            cb.selection_write_done(&session, serial, true).await?;
            served += 1;
            println!("served paste request #{served} ({mime}, serial {serial})");
        }
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    };
    let paste = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let t = Instant::now();
        let out = tokio::process::Command::new("wl-paste")
            .arg("--no-newline")
            .output()
            .await;
        (out, t.elapsed())
    };
    tokio::select! {
        r = serve => { r?; println!("transfer stream ended"); }
        (out, took) = paste => match out {
            Ok(out) => {
                let got = String::from_utf8_lossy(&out.stdout);
                println!(
                    "wl-paste (another app) got {:?} in {took:?} -> {}",
                    got,
                    if got == payload { "MATCH" } else { "different" }
                );
            }
            Err(e) => println!("wl-paste failed: {e}"),
        },
        () = tokio::time::sleep(Duration::from_secs(10)) => println!("write test timed out"),
    }
    session.close().await?;
    Ok(())
}

// ----------------------------------------------------------------- capture

async fn capture() -> Res {
    let ic = InputCapture::new().await?;
    println!(
        "InputCapture portal v{}, supported {:?}",
        ic.version(),
        ic.supported_capabilities().await?
    );
    let (session, caps) = ic
        .create_session(
            None,
            CreateSessionOptions::default()
                .set_capabilities(Capabilities::KEYBOARD | Capabilities::POINTER),
        )
        .await?;
    println!("session capabilities: {caps:?}");
    let fd = ic.connect_to_eis(&session, Default::default()).await?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    let context = ei::Context::new(stream)?;
    context.flush()?;
    let (_conn, mut events) = context
        .handshake_tokio("noosync-phase0", ei::handshake::ContextType::Receiver)
        .await?;

    let zones = ic.zones(&session, Default::default()).await?.response()?;
    for r in zones.regions() {
        println!(
            "zone {}x{} at ({}, {})",
            r.width(),
            r.height(),
            r.x_offset(),
            r.y_offset()
        );
    }
    // One barrier on the outer right edge of the right-most zone.
    let right = zones
        .regions()
        .iter()
        .max_by_key(|r| r.x_offset() + r.width() as i32)
        .ok_or("no zones")?;
    let x = right.x_offset() + right.width() as i32;
    let (y0, y1) = (right.y_offset(), right.y_offset() + right.height() as i32 - 1);
    let barrier = Barrier::new(BarrierID::new(1).ok_or("id")?, BarrierPosition::new(x, y0, x, y1));
    let resp = ic
        .set_pointer_barriers(&session, &[barrier], zones.zone_set(), Default::default())
        .await?
        .response()?;
    println!(
        "barrier at x={x}, y {y0}..{y1}; failed barriers: {:?}",
        resp.failed_barriers()
    );
    // One loop drives libei from the start (the seat is bound as soon as it
    // is announced, before any activation), the activation signals and the
    // auto-release timer.
    ic.enable(&session, Default::default()).await?;
    let mut activated = Box::pin(ic.receive_activated().await?);
    println!("CAPTURE TEST: push the mouse past the RIGHT edge of the right-hand screen.");
    println!("Capture releases itself after 5 s (or press ESC). Up to 3 rounds, 180 s total.");

    struct Round {
        n: u32,
        t0: Instant,
        id: Option<u32>,
        cursor: Option<(f32, f32)>,
        motions: u32,
        keys: u32,
        dx: f32,
        dy: f32,
        first: Option<Duration>,
    }
    let mut round: Option<Round> = None;
    let mut done_rounds = 0u32;
    let release_timer = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(release_timer);
    loop {
        let mut release_now = false;
        tokio::select! {
            act = activated.next() => {
                let Some(act) = act else { break };
                done_rounds += 1;
                println!("round {done_rounds}: activated at cursor {:?}", act.cursor_position());
                round = Some(Round {
                    n: done_rounds, t0: Instant::now(), id: act.activation_id(),
                    cursor: act.cursor_position(), motions: 0, keys: 0, dx: 0.0, dy: 0.0, first: None,
                });
                release_timer.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(5));
            }
            () = &mut release_timer, if round.is_some() => release_now = true,
            ev = events.next() => {
                let Some(ev) = ev else { println!("ei stream ended"); break };
                match ev? {
                    EiEvent::SeatAdded(seat) => {
                        println!("ei: seat added, binding pointer + keyboard");
                        seat.seat.bind_capabilities(
                            DeviceCapability::Pointer
                                | DeviceCapability::PointerAbsolute
                                | DeviceCapability::Keyboard
                                | DeviceCapability::Scroll
                                | DeviceCapability::Button,
                        );
                        context.flush()?;
                    }
                    EiEvent::DeviceAdded(d) => println!("ei: device added: {:?}", d.device.name()),
                    EiEvent::DeviceResumed(_) => println!("ei: device resumed"),
                    EiEvent::DevicePaused(_) => println!("ei: device paused"),
                    EiEvent::DeviceStartEmulating(_) => println!("ei: start emulating"),
                    EiEvent::DeviceStopEmulating(_) => println!("ei: stop emulating"),
                    EiEvent::Disconnected(_) => { println!("ei: disconnected"); break }
                    EiEvent::PointerMotion(m) => if let Some(r) = round.as_mut() {
                        r.first.get_or_insert(r.t0.elapsed());
                        r.motions += 1; r.dx += m.dx; r.dy += m.dy;
                    },
                    EiEvent::KeyboardKey(k) => if let Some(r) = round.as_mut() {
                        r.first.get_or_insert(r.t0.elapsed());
                        r.keys += 1;
                        if k.key == 1 { release_now = true; } // ESC
                    },
                    _ => {}
                }
            }
        }
        if release_now {
            if let Some(r) = round.take() {
                println!(
                    "round {}: {} pointer motions (sum dx {:.0}, dy {:.0}), {} key events, first event after {:?}",
                    r.n, r.motions, r.dx, r.dy, r.keys, r.first
                );
                let (cx, cy) = r.cursor.unwrap_or((x as f32, y0 as f32));
                ic.release(
                    &session,
                    ReleaseOptions::default()
                        .set_activation_id(r.id)
                        .set_cursor_position(((cx - 50.0) as f64, cy as f64)),
                )
                .await?;
                println!("round {}: released, pointer returned", r.n);
                if r.n >= 3 { break; }
            }
        }
    }
    session.close().await?;
    Ok(())
}
