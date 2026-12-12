//! System audio for Noosync: capture what this computer plays (its speaker
//! output) and play audio received from another device.
//!
//! The wire format is fixed: 48 kHz, stereo, signed 16-bit little-endian
//! PCM, in 10 ms chunks (about 1.5 Mbit/s). Backends convert to and from
//! the device's native rate and channel count.
//!
//! * Linux: PipeWire. Capture uses a stream with `stream.capture.sink`,
//!   which records the monitor of the default output, so no extra setup is
//!   needed. Playback uses a normal output stream.
//! * Windows: WASAPI through `cpal`. Capture is loopback on the default
//!   render device; playback uses the default render device.
//!
//! `NOOSYNC_AUDIO_TEST_TONE=1` replaces the platform with a 440 Hz tone
//! source and a counting sink (for tests).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod win;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
/// Frames per chunk (10 ms).
pub const CHUNK_FRAMES: usize = 480;
/// Samples per chunk (all channels).
pub const CHUNK_SAMPLES: usize = CHUNK_FRAMES * CHANNELS as usize;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("audio is not supported here: {0}")]
    Unsupported(String),
    #[error("audio device error: {0}")]
    Backend(String),
}

/// Running capture. Chunks of `CHUNK_SAMPLES` interleaved samples arrive on
/// `chunks`. Capture stops when this is dropped.
pub struct Capture {
    pub chunks: mpsc::Receiver<Vec<i16>>,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

impl Capture {
    pub fn new(chunks: mpsc::Receiver<Vec<i16>>, stop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            chunks,
            stop: Some(Box::new(stop)),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(f) = self.stop.take() {
            f();
        }
    }
}

/// Running playback. `push` received samples; the device pulls them.
/// Playback stops when this is dropped.
pub struct Playback {
    buffer: Arc<JitterBuffer>,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

impl Playback {
    pub fn new(buffer: Arc<JitterBuffer>, stop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            buffer,
            stop: Some(Box::new(stop)),
        }
    }

    pub fn push(&self, samples: &[i16]) {
        self.buffer.push(samples);
    }

    /// Audio waiting to be played, in milliseconds.
    pub fn buffered_ms(&self) -> f32 {
        self.buffer.buffered_ms()
    }

    /// Times the buffer was trimmed because audio arrived faster than it
    /// played, and times it ran dry.
    pub fn counters(&self) -> (u64, u64) {
        let s = self.buffer.lock();
        (s.trimmed, s.underruns)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let Some(f) = self.stop.take() {
            f();
        }
    }
}

/// Holds received samples between the network and the device. It starts
/// playing once `TARGET_MS` is buffered, refills to that level after running
/// dry, and drops the oldest audio when more than `MAX_MS` piles up, so
/// latency stays bounded.
#[derive(Default)]
pub struct JitterBuffer {
    state: Mutex<JitterState>,
}

#[derive(Default)]
struct JitterState {
    samples: VecDeque<i16>,
    playing: bool,
    trimmed: u64,
    underruns: u64,
}

const TARGET_MS: usize = 40;
const MAX_MS: usize = 150;
const fn ms_to_samples(ms: usize) -> usize {
    RATE as usize * CHANNELS as usize * ms / 1000
}

impl JitterBuffer {
    fn lock(&self) -> std::sync::MutexGuard<'_, JitterState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, samples: &[i16]) {
        let mut s = self.lock();
        s.samples.extend(samples.iter().copied());
        if s.samples.len() > ms_to_samples(MAX_MS) {
            let excess = s.samples.len() - ms_to_samples(TARGET_MS);
            // Keep whole frames so channels never swap.
            let excess = excess - excess % CHANNELS as usize;
            s.samples.drain(..excess);
            s.trimmed += 1;
        }
    }

    /// Fill `out` (interleaved stereo at `RATE`) with audio or silence.
    pub fn pull(&self, out: &mut [i16]) {
        let mut s = self.lock();
        if !s.playing && s.samples.len() >= ms_to_samples(TARGET_MS) {
            s.playing = true;
        }
        if !s.playing {
            out.fill(0);
            return;
        }
        let n = out.len().min(s.samples.len());
        for (o, v) in out.iter_mut().zip(s.samples.drain(..n)) {
            *o = v;
        }
        if n < out.len() {
            out[n..].fill(0);
            s.playing = false;
            s.underruns += 1;
        }
    }

    pub fn buffered_ms(&self) -> f32 {
        self.lock().samples.len() as f32 * 1000.0 / (RATE as f32 * CHANNELS as f32)
    }
}

/// Linear resampler for interleaved stereo `f32`, with state carried
/// between calls. Good enough for speech and music monitoring.
pub struct Resampler {
    step: f64,
    pos: f64,
    prev: [f32; 2],
}

impl Resampler {
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        Self {
            step: f64::from(from_rate.max(1)) / f64::from(to_rate.max(1)),
            pos: 0.0,
            prev: [0.0; 2],
        }
    }

    /// Resample stereo frames in `input`, appending to `out`.
    pub fn process(&mut self, input: &[[f32; 2]], out: &mut Vec<[f32; 2]>) {
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            return;
        }
        // Positions are relative to `prev` (index -1) followed by `input`.
        let n = input.len() as f64;
        while self.pos < n {
            let i = self.pos.floor();
            let frac = (self.pos - i) as f32;
            let i = i as isize;
            let a = if i == 0 {
                self.prev
            } else {
                input[(i - 1) as usize]
            };
            let b = input[i as usize];
            out.push([a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]);
            self.pos += self.step;
        }
        self.pos -= n;
        if let Some(last) = input.last() {
            self.prev = *last;
        }
    }
}

/// Interleaved samples with `channels` channels -> stereo frames.
pub fn to_stereo(samples: &[f32], channels: usize) -> Vec<[f32; 2]> {
    let ch = channels.max(1);
    samples
        .chunks_exact(ch)
        .map(|f| if ch == 1 { [f[0], f[0]] } else { [f[0], f[1]] })
        .collect()
}

pub fn f32_to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0) as i16
}

pub fn i16_to_f32(v: i16) -> f32 {
    f32::from(v) / 32768.0
}

pub trait AudioPlatform: Send + Sync {
    fn name(&self) -> &'static str;
    /// Start recording this computer's audio output.
    fn start_capture(&self) -> Result<Capture, AudioError>;
    /// Start playing received audio on this computer's output.
    fn start_playback(&self) -> Result<Playback, AudioError>;
}

/// The audio facility for this system.
pub fn platform() -> Arc<dyn AudioPlatform> {
    if std::env::var_os("NOOSYNC_AUDIO_TEST_TONE").is_some() {
        return Arc::new(TestTone::default());
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::PipeWire)
    }
    #[cfg(windows)]
    {
        Arc::new(win::Wasapi)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Arc::new(Unsupported)
    }
}

pub struct Unsupported;

impl AudioPlatform for Unsupported {
    fn name(&self) -> &'static str {
        "unsupported"
    }
    fn start_capture(&self) -> Result<Capture, AudioError> {
        Err(AudioError::Unsupported(
            "no audio backend for this system".into(),
        ))
    }
    fn start_playback(&self) -> Result<Playback, AudioError> {
        Err(AudioError::Unsupported(
            "no audio backend for this system".into(),
        ))
    }
}

/// A 440 Hz tone source and a sink that counts what it plays.
#[derive(Default)]
pub struct TestTone {
    pub played: Arc<Mutex<u64>>,
}

impl AudioPlatform for TestTone {
    fn name(&self) -> &'static str {
        "test-tone"
    }

    fn start_capture(&self) -> Result<Capture, AudioError> {
        let (tx, rx) = mpsc::channel(32);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = stop.clone();
        std::thread::Builder::new()
            .name("noosync-tone".into())
            .spawn(move || {
                let mut phase = 0.0f32;
                let step = 440.0 * std::f32::consts::TAU / RATE as f32;
                while !s.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut chunk = Vec::with_capacity(CHUNK_SAMPLES);
                    for _ in 0..CHUNK_FRAMES {
                        let v = f32_to_i16(phase.sin() * 0.25);
                        chunk.push(v);
                        chunk.push(v);
                        phase = (phase + step) % std::f32::consts::TAU;
                    }
                    if tx.blocking_send(chunk).is_err() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            })
            .map_err(|e| AudioError::Backend(e.to_string()))?;
        Ok(Capture::new(rx, move || {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }))
    }

    fn start_playback(&self) -> Result<Playback, AudioError> {
        let buffer = Arc::new(JitterBuffer::default());
        let b = buffer.clone();
        let played = self.played.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = stop.clone();
        std::thread::Builder::new()
            .name("noosync-sink".into())
            .spawn(move || {
                let mut out = vec![0i16; CHUNK_SAMPLES];
                while !s.load(std::sync::atomic::Ordering::Relaxed) {
                    b.pull(&mut out);
                    if out.iter().any(|v| *v != 0) {
                        *played.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            })
            .map_err(|e| AudioError::Backend(e.to_string()))?;
        Ok(Playback::new(buffer, move || {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_buffer_primes_trims_and_recovers() {
        let b = JitterBuffer::default();
        let mut out = vec![0i16; CHUNK_SAMPLES];
        // Below the target: silence.
        b.push(&vec![7; CHUNK_SAMPLES]);
        b.pull(&mut out);
        assert!(out.iter().all(|v| *v == 0));
        // Reach the target: plays.
        for _ in 0..4 {
            b.push(&vec![7; CHUNK_SAMPLES]);
        }
        b.pull(&mut out);
        assert!(out.iter().all(|v| *v == 7));
        // A flood is trimmed back to the target.
        for _ in 0..100 {
            b.push(&vec![9; CHUNK_SAMPLES]);
        }
        assert!(b.buffered_ms() <= MAX_MS as f32 + 10.0);
        assert!(b.lock().trimmed > 0);
        // Running dry counts an underrun and waits to refill.
        let mut big = vec![0i16; ms_to_samples(1000)];
        b.pull(&mut big);
        assert_eq!(b.lock().underruns, 1);
        assert!(!b.lock().playing);
    }

    #[test]
    fn resampler_keeps_duration_and_level() {
        let mut r = Resampler::new(44_100, 48_000);
        let input = vec![[0.5f32, -0.5]; 441];
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&input, &mut out);
        }
        // 1 s at 44.1 kHz -> about 1 s at 48 kHz.
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{}", out.len());
        assert!(
            out[1000..]
                .iter()
                .all(|f| (f[0] - 0.5).abs() < 1e-6 && (f[1] + 0.5).abs() < 1e-6)
        );
    }

    #[test]
    fn mono_and_multichannel_become_stereo() {
        assert_eq!(to_stereo(&[0.1, 0.2], 1), vec![[0.1, 0.1], [0.2, 0.2]]);
        assert_eq!(
            to_stereo(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6], 3),
            vec![[0.1, 0.2], [0.4, 0.5]]
        );
    }

    #[tokio::test]
    async fn tone_reaches_the_sink() {
        let p = TestTone::default();
        let mut cap = p.start_capture().unwrap();
        let play = p.start_playback().unwrap();
        for _ in 0..20 {
            let c = cap.chunks.recv().await.unwrap();
            assert_eq!(c.len(), CHUNK_SAMPLES);
            play.push(&c);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(*p.played.lock().unwrap() > 0);
    }
}
