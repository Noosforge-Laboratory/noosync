//! The boundary between the agent and the OS.
//!
//! Each OS facility runs in its own task or thread and is driven through
//! bounded channels, so the agent never calls OS APIs directly, every handle
//! is `Send`, and tests can substitute [`mock`](crate::mock) backends.

use tokio::sync::mpsc;

use crate::event::InputEvent;
use crate::layout::{Desktop, Edge, Zone};

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("not supported on this platform: {0}")]
    Unsupported(String),
    #[error("permission was not granted by the operating system: {0}")]
    Denied(String),
    #[error("input backend failed: {0}")]
    Backend(String),
    #[error("input backend stopped")]
    Stopped,
}

/// Capacity used for every backend channel.
pub const CHANNEL_CAPACITY: usize = 1024;

// ---------------------------------------------------------------- capture

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureCmd {
    /// Watch the given stretches of the local desktop's edges.
    Arm { desktop: Desktop, zones: Vec<Zone> },
    /// Give the pointer back to the local desktop at `(x, y)`.
    Release { x: f32, y: f32 },
    /// Stop watching edges (keeps the OS session if possible).
    Disarm,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureEvent {
    /// The OS asked the user for permission (a dialog is waiting).
    PermissionPending,
    /// Ready; edges are armed.
    Armed,
    /// The pointer crossed `edge` at `(x, y)`; local input is now captured.
    Activated {
        edge: Edge,
        x: f32,
        y: f32,
    },
    /// Captured input while activated.
    Input(InputEvent),
    /// The OS ended the capture on its own (e.g. a system shortcut).
    Deactivated,
    /// Something was dragged to `edge` and dropped on the catcher there:
    /// it is meant for the device beyond that edge.
    Dropped {
        edge: Edge,
        x: f32,
        y: f32,
        data: DropData,
    },
    Failed(String),
}

pub struct CaptureHandle {
    pub cmd: mpsc::Sender<CaptureCmd>,
    pub events: mpsc::Receiver<CaptureEvent>,
}

// ----------------------------------------------------------------- inject

#[derive(Debug, Clone, PartialEq)]
pub enum InjectCmd {
    Events(Vec<InputEvent>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum InjectEvent {
    PermissionPending,
    Ready { absolute: bool },
    Failed(String),
}

pub struct InjectHandle {
    pub cmd: mpsc::Sender<InjectCmd>,
    pub events: mpsc::Receiver<InjectEvent>,
}

// ---------------------------------------------------------- drag and drop

/// What a drag and drop carried.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DropData {
    pub files: Vec<std::path::PathBuf>,
    /// An http(s) address (a dragged link or browser tab icon).
    pub url: Option<String>,
    pub text: Option<String>,
}

impl DropData {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.url.is_none() && self.text.is_none()
    }
}

// -------------------------------------------------------------- clipboard

#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardCmd {
    /// Make `text` the local clipboard content.
    SetText(String),
    /// Put a PNG image on the local clipboard, with the text copied along
    /// with it if any (so pasting into a text field still works).
    SetImage { png: Vec<u8>, text: Option<String> },
    /// Put local files on the clipboard (as if copied in the file manager).
    SetFiles(Vec<std::path::PathBuf>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardEvent {
    PermissionPending,
    Ready,
    /// The local clipboard now holds this text (changed by a local app).
    Changed(String),
    /// The local clipboard now holds an image (PNG), maybe with text.
    ChangedImage {
        png: Vec<u8>,
        text: Option<String>,
    },
    /// Files were copied in a local file manager.
    ChangedFiles(Vec<std::path::PathBuf>),
    Failed(String),
}

pub struct ClipboardHandle {
    pub cmd: mpsc::Sender<ClipboardCmd>,
    pub events: mpsc::Receiver<ClipboardEvent>,
}

// --------------------------------------------------------------- platform

/// Factory for the OS facilities. Starting a facility may show an OS
/// permission dialog; that is reported as a `PermissionPending` event, never
/// awaited here.
pub trait Platform: Send + Sync {
    fn name(&self) -> &'static str;
    /// Current monitor layout, in the coordinates used by capture/inject.
    fn displays(&self) -> Result<Desktop, InputError>;
    fn start_capture(&self) -> Result<CaptureHandle, InputError>;
    fn start_inject(&self) -> Result<InjectHandle, InputError>;
    fn start_clipboard(&self) -> Result<ClipboardHandle, InputError>;
}

/// A platform with no input support (used where nothing is implemented).
pub struct Unsupported;

impl Platform for Unsupported {
    fn name(&self) -> &'static str {
        "unsupported"
    }
    fn displays(&self) -> Result<Desktop, InputError> {
        Err(InputError::Unsupported(std::env::consts::OS.into()))
    }
    fn start_capture(&self) -> Result<CaptureHandle, InputError> {
        Err(InputError::Unsupported(std::env::consts::OS.into()))
    }
    fn start_inject(&self) -> Result<InjectHandle, InputError> {
        Err(InputError::Unsupported(std::env::consts::OS.into()))
    }
    fn start_clipboard(&self) -> Result<ClipboardHandle, InputError> {
        Err(InputError::Unsupported(std::env::consts::OS.into()))
    }
}
