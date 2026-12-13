//! Noosync input sharing (software KVM): the platform-neutral event model,
//! key code tables, desktop layout logic and the OS backends.

pub mod backend;
pub mod event;
pub mod keymap;
pub mod layout;
#[cfg(target_os = "linux")]
mod linux;
pub mod mock;
#[cfg(windows)]
mod win;

#[cfg(windows)]
mod win_catcher;
#[cfg(windows)]
pub mod win_drop;

pub use backend::{InputError, Platform};

/// Text of the drop catcher shown when something is dragged to an edge
/// (Windows; elsewhere nothing happens).
pub fn set_drop_label(_text: &str) {
    #[cfg(windows)]
    win_catcher::set_label(_text);
}
pub use event::InputEvent;
pub use layout::{Desktop, Edge, Rect};

/// The input platform for this build. `state_dir` holds backend state such
/// as the Linux portal restore token.
pub fn platform(state_dir: &std::path::Path) -> Box<dyn Platform> {
    #[cfg(target_os = "linux")]
    return Box::new(linux::LinuxPlatform::new(state_dir.to_path_buf()));
    #[cfg(windows)]
    {
        let _ = state_dir;
        Box::new(win::WindowsPlatform::new())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = state_dir;
        Box::new(backend::Unsupported)
    }
}
