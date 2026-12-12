//! Noosync input sharing (software KVM): the platform-neutral event model,
//! key code tables, desktop layout logic and the OS backends.

pub mod backend;
pub mod event;
pub mod keymap;
pub mod layout;
pub mod mock;

pub use backend::{InputError, Platform};
pub use event::InputEvent;
pub use layout::{Desktop, Edge, Rect};

/// The input platform for this build.
pub fn platform() -> Box<dyn Platform> {
    Box::new(backend::Unsupported)
}
