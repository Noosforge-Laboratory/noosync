//! Screen sources. A source runs on its own thread and publishes the latest
//! frame; dropping the [`ScreenHandle`] stops it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::{Frame, ScreenError};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenSettings {
    pub max_fps: f32,
    /// Monitor index (0 = primary/first). `None` = the whole desktop.
    pub monitor: Option<usize>,
}

impl Default for ScreenSettings {
    fn default() -> Self {
        Self {
            max_fps: 30.0,
            monitor: None,
        }
    }
}

/// Status changes of a running source.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceStatus {
    Starting,
    PermissionPending,
    Running,
    Failed(String),
}

pub struct ScreenHandle {
    pub frames: watch::Receiver<Option<Frame>>,
    pub status: watch::Receiver<SourceStatus>,
    stop: Arc<AtomicBool>,
    area: Arc<std::sync::Mutex<Vec<[i32; 4]>>>,
}

impl ScreenHandle {
    /// For source implementations: create a handle plus the producer side.
    pub fn channel() -> (Self, Producer) {
        let (ftx, frames) = watch::channel(None);
        let (stx, status) = watch::channel(SourceStatus::Starting);
        let stop = Arc::new(AtomicBool::new(false));
        let area = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Self {
                frames,
                status,
                stop: stop.clone(),
                area: area.clone(),
            },
            Producer {
                frames: ftx,
                status: stx,
                stop,
                seq: 0,
                area,
            },
        )
    }

    /// The monitors the picture shows, in desktop coordinates (x, y, width,
    /// height), when the source knows them (the Linux portal). The picture
    /// spans their bounding box. Empty: the source shows the whole desktop.
    pub fn monitors(&self) -> Vec<[i32; 4]> {
        self.area.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for ScreenHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Producer side used by source threads.
pub struct Producer {
    frames: watch::Sender<Option<Frame>>,
    status: watch::Sender<SourceStatus>,
    stop: Arc<AtomicBool>,
    seq: u64,
    area: Arc<std::sync::Mutex<Vec<[i32; 4]>>>,
}

impl Producer {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.frames.is_closed()
    }
    pub fn set_monitors(&self, m: Vec<[i32; 4]>) {
        *self.area.lock().unwrap_or_else(|e| e.into_inner()) = m;
    }
    pub fn status(&self, s: SourceStatus) {
        let _ = self.status.send(s);
    }
    pub fn publish(&mut self, width: u32, height: u32, stride: usize, data: Vec<u8>) {
        self.seq += 1;
        let _ = self.frames.send(Some(Frame {
            width,
            height,
            stride,
            data: Arc::new(data),
            captured: Instant::now(),
            seq: self.seq,
        }));
    }
}

pub trait ScreenPlatform: Send + Sync {
    fn name(&self) -> &'static str;
    fn start(&self, settings: ScreenSettings) -> Result<ScreenHandle, ScreenError>;
}

pub struct Unsupported;

impl ScreenPlatform for Unsupported {
    fn name(&self) -> &'static str {
        "unsupported"
    }
    fn start(&self, _: ScreenSettings) -> Result<ScreenHandle, ScreenError> {
        Err(ScreenError::Unsupported(std::env::consts::OS.into()))
    }
}

/// Synthetic desktop: a static "text" background with a moving window and
/// a frame counter strip. Used by tests and benchmarks.
pub struct TestPattern {
    pub width: u32,
    pub height: u32,
}

impl ScreenPlatform for TestPattern {
    fn name(&self) -> &'static str {
        "test-pattern"
    }
    fn start(&self, settings: ScreenSettings) -> Result<ScreenHandle, ScreenError> {
        let (handle, mut p) = ScreenHandle::channel();
        let (w, h) = (self.width as usize, self.height as usize);
        let interval = Duration::from_secs_f32(1.0 / settings.max_fps.clamp(1.0, 240.0));
        std::thread::Builder::new()
            .name("noosync-test-pattern".into())
            .spawn(move || {
                let mut base = vec![220u8; w * h * 4];
                for y in 0..h {
                    for x in 0..w {
                        if (x / 6 + y / 14) % 5 == 0 {
                            base[(y * w + x) * 4..(y * w + x) * 4 + 3]
                                .copy_from_slice(&[40, 40, 40]);
                        }
                    }
                }
                p.status(SourceStatus::Running);
                let mut n = 0usize;
                let mut next = Instant::now();
                while !p.stopped() {
                    let mut f = base.clone();
                    let (bw, bh) = (w / 6, h / 5);
                    let ox = (n * 9) % (w - bw).max(1);
                    let oy = (n * 4) % (h - bh).max(1);
                    for y in oy..oy + bh {
                        for x in ox..ox + bw {
                            let i = (y * w + x) * 4;
                            f[i..i + 3].copy_from_slice(&[(n * 3) as u8, 120, (x % 256) as u8]);
                        }
                    }
                    p.publish(w as u32, h as u32, w * 4, f);
                    n += 1;
                    next += interval;
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else {
                        next = now;
                    }
                }
            })
            .map_err(|e| ScreenError::Capture(e.to_string()))?;
        Ok(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_pattern_publishes_and_stops() {
        let src = TestPattern {
            width: 64,
            height: 48,
        };
        let mut h = src
            .start(ScreenSettings {
                max_fps: 100.0,
                monitor: None,
            })
            .unwrap();
        h.frames.changed().await.unwrap();
        let first = h.frames.borrow_and_update().clone().unwrap();
        h.frames.changed().await.unwrap();
        let second = h.frames.borrow().clone().unwrap();
        assert_eq!((first.width, first.height, first.stride), (64, 48, 256));
        assert!(second.seq > first.seq);
        assert_ne!(first.data, second.data);
        drop(h); // the thread notices and exits
    }
}
