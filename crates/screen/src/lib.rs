//! Noosync remote desktop media: captured frames, BGRA -> I420 conversion,
//! H.264 encoding/decoding (OpenH264, built from source) and screen sources.
//!
//! Sources publish the *latest* frame through a `watch` channel: a slow
//! encoder or network never builds a queue of stale frames, it just skips
//! to the newest one. That keeps latency bounded under load.

pub mod codec;
pub mod convert;
pub mod source;

use std::sync::Arc;
use std::time::Instant;

pub use codec::{EncodeSettings, Packet, VideoDecoder, VideoEncoder};
pub use source::{ScreenHandle, ScreenPlatform, ScreenSettings, TestPattern};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod win_dxgi;

/// The screen capture platform of this OS.
///
/// Developer aid: `NOOSYNC_SCREEN_TEST_PATTERN=1920x1080` replaces the real
/// screen with a synthetic moving pattern (for measuring the pipeline and
/// trying the viewer on machines whose capture backend is not built yet).
///
/// `state_dir` keeps the Linux portal's restore token (approve once).
pub fn platform(state_dir: &std::path::Path) -> Box<dyn ScreenPlatform> {
    if let Some((w, h)) = std::env::var("NOOSYNC_SCREEN_TEST_PATTERN")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?))
        })
        .filter(|(w, h)| (16..=7680).contains(w) && (16..=4320).contains(h))
    {
        return Box::new(TestPattern {
            width: w,
            height: h,
        });
    }
    #[cfg(windows)]
    {
        let _ = state_dir;
        Box::new(win::GdiCapture)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::PortalCapture::new(state_dir))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = state_dir;
        Box::new(source::Unsupported)
    }
}

/// A captured frame, 32-bit BGRA (byte order B, G, R, A).
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (>= width * 4).
    pub stride: usize,
    pub data: Arc<Vec<u8>>,
    pub captured: Instant,
    /// Increases by one for every new frame from the same source.
    pub seq: u64,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ScreenError {
    #[error("screen capture is not supported here: {0}")]
    Unsupported(String),
    #[error("screen capture permission was not granted: {0}")]
    Denied(String),
    #[error("video codec error: {0}")]
    Codec(String),
    #[error("screen capture failed: {0}")]
    Capture(String),
}
