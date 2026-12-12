//! PipeWire backend: capture the default output's monitor, play to the
//! default output. Each stream runs its own PipeWire main loop on a thread;
//! dropping the handle quits that loop.

use std::sync::Arc;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;
use tokio::sync::mpsc;

use crate::{
    AudioError, AudioPlatform, CHANNELS, CHUNK_SAMPLES, Capture, JitterBuffer, Playback, RATE,
};

pub struct PipeWire;

const FRAME_BYTES: usize = 2 * CHANNELS as usize;

fn format_param() -> Result<Vec<u8>, AudioError> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::S16LE);
    info.set_rate(RATE);
    info.set_channels(u32::from(CHANNELS));
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map(|(c, _)| c.into_inner())
    .map_err(|e| AudioError::Backend(format!("format: {e:?}")))
}

/// Run `body` on a new thread with a PipeWire main loop; returns a function
/// that stops it. `body` sets up streams and must return the objects to keep
/// alive while the loop runs.
fn run_loop<F>(name: &str, body: F) -> Result<impl FnOnce() + Send + 'static, AudioError>
where
    F: FnOnce(
            &pw::main_loop::MainLoopRc,
            &pw::core::CoreRc,
        ) -> Result<Box<dyn std::any::Any>, AudioError>
        + Send
        + 'static,
{
    let (stop_tx, stop_rx) = pw::channel::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), AudioError>>();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            pw::init();
            let setup = (|| {
                let mainloop = pw::main_loop::MainLoopRc::new(None)
                    .map_err(|e| AudioError::Backend(e.to_string()))?;
                let context = pw::context::ContextRc::new(&mainloop, None)
                    .map_err(|e| AudioError::Backend(e.to_string()))?;
                let core = context.connect_rc(None).map_err(|e| {
                    AudioError::Unsupported(format!("PipeWire is not running: {e}"))
                })?;
                let keep = body(&mainloop, &core)?;
                Ok::<_, AudioError>((mainloop, context, core, keep))
            })();
            match setup {
                Ok((mainloop, _context, _core, _keep)) => {
                    let ml = mainloop.clone();
                    let _rx = stop_rx.attach(mainloop.loop_(), move |()| ml.quit());
                    let _ = ready_tx.send(Ok(()));
                    mainloop.run();
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| AudioError::Backend(e.to_string()))?;
    ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| AudioError::Backend("PipeWire did not start".into()))??;
    Ok(move || {
        let _ = stop_tx.send(());
    })
}

impl AudioPlatform for PipeWire {
    fn name(&self) -> &'static str {
        "pipewire"
    }

    fn start_capture(&self) -> Result<Capture, AudioError> {
        let (tx, rx) = mpsc::channel::<Vec<i16>>(64);
        let stop = run_loop("noosync-audio-capture", move |_ml, core| {
            let props = properties! {
                *pw::keys::MEDIA_TYPE => "Audio",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Music",
                *pw::keys::STREAM_CAPTURE_SINK => "true",
                *pw::keys::NODE_LATENCY => "480/48000",
                *pw::keys::APP_NAME => "Noosync",
            };
            let stream = pw::stream::StreamRc::new(core.clone(), "noosync-capture", props)
                .map_err(|e| AudioError::Backend(e.to_string()))?;
            let mut pending: Vec<i16> = Vec::with_capacity(CHUNK_SAMPLES * 2);
            let listener = stream
                .add_local_listener_with_user_data(())
                .process(move |stream, _| {
                    let Some(mut buffer) = stream.dequeue_buffer() else {
                        return;
                    };
                    let datas = buffer.datas_mut();
                    let Some(data) = datas.first_mut() else {
                        return;
                    };
                    let size = data.chunk().size() as usize;
                    let offset = data.chunk().offset() as usize;
                    let Some(bytes) = data.data() else { return };
                    let end = (offset + size).min(bytes.len());
                    let bytes = &bytes[offset.min(end)..end];
                    for s in bytes.as_chunks::<2>().0 {
                        pending.push(i16::from_le_bytes(*s));
                    }
                    while pending.len() >= CHUNK_SAMPLES {
                        let chunk: Vec<i16> = pending.drain(..CHUNK_SAMPLES).collect();
                        // Full channel: the network is behind; drop, never block
                        // the audio thread.
                        let _ = tx.try_send(chunk);
                    }
                })
                .register()
                .map_err(|e| AudioError::Backend(e.to_string()))?;
            let values = format_param()?;
            let mut params =
                [Pod::from_bytes(&values)
                    .ok_or_else(|| AudioError::Backend("format pod".into()))?];
            stream
                .connect(
                    spa::utils::Direction::Input,
                    None,
                    pw::stream::StreamFlags::AUTOCONNECT
                        | pw::stream::StreamFlags::MAP_BUFFERS
                        | pw::stream::StreamFlags::RT_PROCESS,
                    &mut params,
                )
                .map_err(|e| AudioError::Backend(e.to_string()))?;
            Ok(Box::new((stream, listener)))
        })?;
        Ok(Capture::new(rx, stop))
    }

    fn start_playback(&self) -> Result<Playback, AudioError> {
        let buffer = Arc::new(JitterBuffer::default());
        let b = buffer.clone();
        let stop = run_loop("noosync-audio-play", move |_ml, core| {
            let props = properties! {
                *pw::keys::MEDIA_TYPE => "Audio",
                *pw::keys::MEDIA_CATEGORY => "Playback",
                *pw::keys::MEDIA_ROLE => "Music",
                *pw::keys::NODE_LATENCY => "480/48000",
                *pw::keys::APP_NAME => "Noosync",
                *pw::keys::NODE_NAME => "noosync-remote-audio",
                *pw::keys::NODE_DESCRIPTION => "Noosync: other device's sound",
            };
            let stream = pw::stream::StreamRc::new(core.clone(), "noosync-playback", props)
                .map_err(|e| AudioError::Backend(e.to_string()))?;
            let mut scratch: Vec<i16> = Vec::new();
            let listener = stream
                .add_local_listener_with_user_data(())
                .process(move |stream, _| {
                    let Some(mut buffer) = stream.dequeue_buffer() else {
                        return;
                    };
                    let datas = buffer.datas_mut();
                    let Some(data) = datas.first_mut() else {
                        return;
                    };
                    let Some(bytes) = data.data() else { return };
                    // One period at most; the buffer may be larger.
                    let frames = (bytes.len() / FRAME_BYTES).min(1024);
                    scratch.resize(frames * CHANNELS as usize, 0);
                    b.pull(&mut scratch);
                    for (dst, s) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(scratch.iter()) {
                        *dst = s.to_le_bytes();
                    }
                    let chunk = data.chunk_mut();
                    *chunk.offset_mut() = 0;
                    *chunk.stride_mut() = FRAME_BYTES as _;
                    *chunk.size_mut() = (frames * FRAME_BYTES) as _;
                })
                .register()
                .map_err(|e| AudioError::Backend(e.to_string()))?;
            let values = format_param()?;
            let mut params =
                [Pod::from_bytes(&values)
                    .ok_or_else(|| AudioError::Backend("format pod".into()))?];
            stream
                .connect(
                    spa::utils::Direction::Output,
                    None,
                    pw::stream::StreamFlags::AUTOCONNECT
                        | pw::stream::StreamFlags::MAP_BUFFERS
                        | pw::stream::StreamFlags::RT_PROCESS,
                    &mut params,
                )
                .map_err(|e| AudioError::Backend(e.to_string()))?;
            Ok(Box::new((stream, listener)))
        })?;
        Ok(Playback::new(buffer, stop))
    }
}
