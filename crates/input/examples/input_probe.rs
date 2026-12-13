//! Exercise the real input backend of this machine, one facility at a time.
//!
//! ```text
//! input_probe displays            # monitor layout as the backend sees it
//! input_probe inject              # move the pointer in a small square, type nothing
//! input_probe type                # type "noosync" into the focused window (after 3 s)
//! input_probe clipboard           # print clipboard changes for 30 s, then set a text
//! input_probe capture [edge]      # capture at an edge (default right), print events;
//!                                 # releases after 5 s or ESC, 3 rounds, 120 s max
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::time::{Duration, Instant};

use noosync_input::InputEvent;
use noosync_input::backend::*;
use noosync_input::layout::Edge;

#[tokio::main]
async fn main() {
    let dir = std::env::temp_dir().join("noosync-input-probe");
    std::fs::create_dir_all(&dir).unwrap();
    let p = noosync_input::platform(&dir);
    println!("backend: {}", p.name());
    let arg = std::env::args().nth(1).unwrap_or_default();
    match arg.as_str() {
        "displays" => println!("{:?}", p.displays()),
        "inject" => inject(&*p, false).await,
        "type" => inject(&*p, true).await,
        "clipboard" => clipboard(&*p).await,
        "capture" => {
            let edge = std::env::args()
                .nth(2)
                .map_or(Edge::Right, |e| e.parse().unwrap());
            if tokio::time::timeout(Duration::from_secs(120), capture(&*p, edge))
                .await
                .is_err()
            {
                println!("120 s limit reached");
            }
        }
        _ => println!("usage: input_probe displays|inject|type|clipboard|capture [edge]"),
    }
}

async fn wait_ready(h: &mut InjectHandle) -> bool {
    loop {
        match tokio::time::timeout(Duration::from_secs(180), h.events.recv()).await {
            Ok(Some(InjectEvent::Ready { absolute })) => {
                println!("injection ready (absolute positioning: {absolute})");
                return true;
            }
            Ok(Some(InjectEvent::PermissionPending)) => {
                println!("answer the system permission dialog...");
            }
            other => {
                println!("injection failed: {other:?}");
                return false;
            }
        }
    }
}

async fn inject(p: &dyn Platform, typing: bool) {
    let desktop = p.displays().unwrap();
    let mut h = p.start_inject().unwrap();
    if !wait_ready(&mut h).await {
        return;
    }
    if typing {
        println!("typing \"noosync\" in 3 s: focus a text field");
        tokio::time::sleep(Duration::from_secs(3)).await;
        // n o o s y n c (HID usages)
        for usage in [0x11, 0x12, 0x12, 0x16, 0x1C, 0x11, 0x06] {
            for pressed in [true, false] {
                h.cmd
                    .send(InjectCmd::Events(vec![InputEvent::Key { usage, pressed }]))
                    .await
                    .unwrap();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    } else {
        let b = desktop.bounds().unwrap();
        let (mut x, mut y) = ((b.x + b.w / 2) as f32, (b.y + b.h / 2) as f32);
        let t = Instant::now();
        for (dx, dy) in [(8.0, 0.0), (0.0, 8.0), (-8.0, 0.0), (0.0, -8.0)] {
            for _ in 0..25 {
                x += dx;
                y += dy;
                h.cmd
                    .send(InjectCmd::Events(vec![InputEvent::Motion { dx, dy, x, y }]))
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
        }
        println!(
            "sent 100 motions in {:?}; the pointer should have drawn a square",
            t.elapsed()
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
}

async fn clipboard(p: &dyn Platform) {
    let mut h = p.start_clipboard().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    println!("copy some text in any app within 30 s...");
    loop {
        match tokio::time::timeout_at(deadline, h.events.recv()).await {
            Ok(Some(ClipboardEvent::Changed(t))) => {
                println!(
                    "clipboard changed: {:?}",
                    t.chars().take(80).collect::<String>()
                );
                break;
            }
            Ok(Some(e)) => println!("{e:?}"),
            Ok(None) => return,
            Err(_) => {
                println!("no change seen");
                break;
            }
        }
    }
    let text = format!("Noosync probe {}", std::process::id());
    h.cmd
        .send(ClipboardCmd::SetText(text.clone()))
        .await
        .unwrap();
    println!("clipboard set to {text:?}; paste it somewhere within 10 s to check");
    tokio::time::sleep(Duration::from_secs(10)).await;
}

async fn capture(p: &dyn Platform, edge: Edge) {
    let desktop = p.displays().unwrap();
    let mut h = p.start_capture().unwrap();
    h.cmd
        .send(CaptureCmd::Arm {
            desktop: desktop.clone(),
            zones: vec![noosync_input::layout::Zone::full(edge)],
        })
        .await
        .unwrap();
    let mut rounds = 0;
    let mut active: Option<(Instant, u32, f32, f32, u32)> = None;
    let mut release_at = tokio::time::Instant::now() + Duration::from_secs(3600);
    loop {
        let ev = tokio::select! {
            ev = h.events.recv() => ev,
            () = tokio::time::sleep_until(release_at), if active.is_some() => None,
        };
        let mut release = ev.is_none() && active.is_some();
        match ev {
            Some(CaptureEvent::Armed) => {
                println!("armed: push the pointer past the {} edge", edge.name())
            }
            Some(CaptureEvent::PermissionPending) => {
                println!("answer the system permission dialog...")
            }
            Some(CaptureEvent::Dropped { edge, data, .. }) => {
                println!("dropped at the {} edge: {data:?}", edge.name())
            }
            Some(CaptureEvent::Activated { edge, x, y }) => {
                rounds += 1;
                println!(
                    "round {rounds}: captured at {edge:?} ({x:.0}, {y:.0}); release after 5 s or ESC"
                );
                active = Some((Instant::now(), 0, 0.0, 0.0, 0));
                release_at = tokio::time::Instant::now() + Duration::from_secs(5);
            }
            Some(CaptureEvent::Input(ev)) => {
                if let Some(a) = active.as_mut() {
                    match ev {
                        InputEvent::Motion { dx, dy, .. } => {
                            a.1 += 1;
                            a.2 += dx;
                            a.3 += dy;
                        }
                        InputEvent::Key { usage, pressed } => {
                            a.4 += 1;
                            println!("  key {usage:#04x} {}", if pressed { "down" } else { "up" });
                            if usage == 0x29 {
                                release = true;
                            }
                        }
                        other => println!("  {other:?}"),
                    }
                }
            }
            Some(CaptureEvent::Deactivated) => {
                println!("the system ended the capture");
                active = None;
            }
            Some(CaptureEvent::Failed(e)) => {
                println!("capture failed: {e}");
                return;
            }
            None => {}
        }
        if release && let Some((t, n, dx, dy, keys)) = active.take() {
            println!(
                "  {n} motions (sum {dx:.0}, {dy:.0}), {keys} key events in {:?}",
                t.elapsed()
            );
            let (x, y) = desktop.point_on_edge(edge, 0.5);
            h.cmd.send(CaptureCmd::Release { x, y }).await.unwrap();
            println!("  released");
            if rounds >= 3 {
                return;
            }
        }
    }
}
