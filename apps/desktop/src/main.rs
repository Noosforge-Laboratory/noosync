//! Noosync desktop application.
//!
//! A thin native client: every action goes through the authenticated local
//! API of the background agent (`noosyncd`). The window never touches the
//! network or the OS integrations directly, and it shows only real state
//! reported by the agent — no placeholder devices or simulated progress.

mod app;
mod backend;
mod components;
mod dock;
#[cfg(target_os = "linux")]
mod dock_x11;
mod layout_editor;
mod screens;
mod theme;
mod viewer;

use std::path::PathBuf;

fn main() -> eframe::Result {
    noosync_core::logging::init("warn,noosync_desktop=info");
    let home = std::env::var_os(noosync_core::paths::HOME_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let paths = match home {
        Some(h) => noosync_core::Paths::under(h),
        None => match noosync_core::Paths::resolve() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("noosync-desktop: {e}");
                std::process::exit(1);
            }
        },
    };
    // Developer aid (with NOOSYNC_DESKTOP_CAPTURE): window size as `WxH`.
    let size = std::env::var("NOOSYNC_DESKTOP_SIZE")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some([w.parse::<f32>().ok()?, h.parse::<f32>().ok()?])
        })
        .unwrap_or([1040.0, 680.0]);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Noosync")
            .with_app_id("dev.noosync.Noosync")
            .with_inner_size(size)
            .with_min_inner_size([760.0, 480.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Noosync",
        options,
        Box::new(move |cc| Ok(Box::new(app::NoosyncApp::new(cc, paths)))),
    )
}
