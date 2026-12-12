//! WASAPI backend through `cpal`: loopback capture of the default render
//! device, playback to the default render device. `cpal` streams are not
//! `Send`, so each lives on its own thread until stopped.

use std::sync::Arc;
use std::sync::mpsc as std_mpsc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use tokio::sync::mpsc;

use crate::{
    AudioError, AudioPlatform, CHANNELS, CHUNK_SAMPLES, Capture, JitterBuffer, Playback, RATE,
    Resampler, f32_to_i16, i16_to_f32, to_stereo,
};

pub struct Wasapi;

fn be(e: impl std::fmt::Display) -> AudioError {
    AudioError::Backend(e.to_string())
}

/// Run `make` on a thread that keeps the returned stream alive until the
/// returned stop function is called.
fn hold_stream<F>(name: &str, make: F) -> Result<impl FnOnce() + Send + 'static, AudioError>
where
    F: FnOnce() -> Result<cpal::Stream, AudioError> + Send + 'static,
{
    let (stop_tx, stop_rx) = std_mpsc::channel::<()>();
    let (ready_tx, ready_rx) = std_mpsc::channel::<Result<(), AudioError>>();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(
            move || match make().and_then(|s| s.play().map(|()| s).map_err(be)) {
                Ok(stream) => {
                    let _ = ready_tx.send(Ok(()));
                    let _ = stop_rx.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            },
        )
        .map_err(be)?;
    ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| AudioError::Backend("audio device did not start".into()))??;
    Ok(move || {
        let _ = stop_tx.send(());
    })
}

fn output_device() -> Result<(cpal::Device, cpal::SupportedStreamConfig), AudioError> {
    let host = cpal::default_host();
    let dev = host
        .default_output_device()
        .ok_or_else(|| AudioError::Unsupported("no audio output device".into()))?;
    let cfg = dev.default_output_config().map_err(be)?;
    Ok((dev, cfg))
}

impl AudioPlatform for Wasapi {
    fn name(&self) -> &'static str {
        "wasapi"
    }

    fn start_capture(&self) -> Result<Capture, AudioError> {
        let (tx, rx) = mpsc::channel::<Vec<i16>>(64);
        let stop = hold_stream("noosync-audio-capture", move || {
            let (dev, cfg) = output_device()?;
            let channels = usize::from(cfg.channels());
            let mut rs = Resampler::new(cfg.sample_rate(), RATE);
            let mut frames = Vec::new();
            let mut pending: Vec<i16> = Vec::with_capacity(CHUNK_SAMPLES * 2);
            let mut handle = move |data: &[f32]| {
                frames.clear();
                rs.process(&to_stereo(data, channels), &mut frames);
                for f in &frames {
                    pending.push(f32_to_i16(f[0]));
                    pending.push(f32_to_i16(f[1]));
                }
                while pending.len() >= CHUNK_SAMPLES {
                    let chunk: Vec<i16> = pending.drain(..CHUNK_SAMPLES).collect();
                    let _ = tx.try_send(chunk);
                }
            };
            let config = cfg.config();
            // Loopback reports a "discontinuity" whenever output goes silent; harmless.
            let err = |_e| {};
            // An input stream on a render device is WASAPI loopback.
            match cfg.sample_format() {
                cpal::SampleFormat::F32 => {
                    dev.build_input_stream::<f32, _, _>(config, move |d, _| handle(d), err, None)
                }
                cpal::SampleFormat::I16 => dev.build_input_stream::<i16, _, _>(
                    config,
                    move |d, _| {
                        let f: Vec<f32> = d.iter().map(|v| i16_to_f32(*v)).collect();
                        handle(&f);
                    },
                    err,
                    None,
                ),
                other => return Err(AudioError::Unsupported(format!("sample format {other:?}"))),
            }
            .map_err(be)
        })?;
        Ok(Capture::new(rx, stop))
    }

    fn start_playback(&self) -> Result<Playback, AudioError> {
        let buffer = Arc::new(JitterBuffer::default());
        let b = buffer.clone();
        let stop = hold_stream("noosync-audio-play", move || {
            let (dev, cfg) = output_device()?;
            let channels = usize::from(cfg.channels());
            let dev_rate = cfg.sample_rate();
            let mut rs = Resampler::new(RATE, dev_rate);
            // Device-rate stereo frames not yet handed to the device.
            let mut ready: std::collections::VecDeque<[f32; 2]> = Default::default();
            let mut pulled = vec![0i16; CHUNK_SAMPLES];
            let mut frames = Vec::new();
            let mut fill = move |out: &mut [f32]| {
                let need = out.len() / channels.max(1);
                while ready.len() < need {
                    b.pull(&mut pulled);
                    let stereo: Vec<[f32; 2]> = pulled
                        .chunks_exact(usize::from(CHANNELS))
                        .map(|f| [i16_to_f32(f[0]), i16_to_f32(f[1])])
                        .collect();
                    frames.clear();
                    rs.process(&stereo, &mut frames);
                    ready.extend(frames.iter().copied());
                }
                for frame in out.chunks_exact_mut(channels.max(1)) {
                    let f = ready.pop_front().unwrap_or([0.0, 0.0]);
                    for (c, v) in frame.iter_mut().enumerate() {
                        *v = match c {
                            0 => f[0],
                            1 => f[1],
                            _ => 0.0,
                        };
                    }
                    if channels == 1 {
                        frame[0] = (f[0] + f[1]) / 2.0;
                    }
                }
            };
            let config = cfg.config();
            let err = |e| eprintln!("noosync audio playback: {e}");
            match cfg.sample_format() {
                cpal::SampleFormat::F32 => {
                    dev.build_output_stream::<f32, _, _>(config, move |d, _| fill(d), err, None)
                }
                cpal::SampleFormat::I16 => {
                    let mut tmp = Vec::new();
                    dev.build_output_stream::<i16, _, _>(
                        config,
                        move |d, _| {
                            tmp.resize(d.len(), 0.0);
                            fill(&mut tmp);
                            for (o, v) in d.iter_mut().zip(&tmp) {
                                *o = f32_to_i16(*v);
                            }
                        },
                        err,
                        None,
                    )
                }
                other => return Err(AudioError::Unsupported(format!("sample format {other:?}"))),
            }
            .map_err(be)
        })?;
        Ok(Playback::new(buffer, stop))
    }
}
