//! Sound sharing: play another device's audio output on this computer.
//!
//! The listener opens a stream with `AudioOpen`; the source needs to have
//! granted it `AUDIO`. The source captures its own output (PipeWire monitor
//! or WASAPI loopback) and sends 10 ms PCM chunks; the listener plays them
//! through a jitter buffer that keeps latency bounded. A device never sends
//! sound to a device whose sound it is playing (that would echo forever).
//!
//! Listening is remembered in the config and resumed at start; a dropped
//! link is retried every few seconds.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noosync_audio::{AudioPlatform, CHANNELS, CHUNK_SAMPLES, RATE};
use noosync_identity::DeviceId;
use noosync_ipc::{AudioInfo, AudioPeer, Event};
use noosync_network::{RecvStream, SendStream};
use noosync_permissions::Capability;
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use tokio::sync::watch;

use crate::{AgentError, Inner};

struct Peer {
    state: String,
    buffered_ms: f32,
    stop: watch::Sender<bool>,
}

pub struct AudioState {
    platform: Arc<dyn AudioPlatform>,
    listening: Mutex<HashMap<DeviceId, Peer>>,
    serving: Mutex<HashMap<DeviceId, Peer>>,
}

impl AudioState {
    pub fn new(platform: Arc<dyn AudioPlatform>) -> Self {
        Self {
            platform,
            listening: Mutex::default(),
            serving: Mutex::default(),
        }
    }

    fn lock(
        m: &Mutex<HashMap<DeviceId, Peer>>,
    ) -> std::sync::MutexGuard<'_, HashMap<DeviceId, Peer>> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `AUDIO` was removed from `peer`: stop sending it sound.
    pub fn permission_removed(&self, peer: DeviceId) {
        if let Some(p) = Self::lock(&self.serving).get(&peer) {
            let _ = p.stop.send(true);
        }
    }
}

fn set_state(map: &Mutex<HashMap<DeviceId, Peer>>, peer: DeviceId, state: &str, buffered_ms: f32) {
    if let Some(p) = AudioState::lock(map).get_mut(&peer) {
        p.state = state.to_string();
        p.buffered_ms = buffered_ms;
    }
}

impl Inner {
    pub fn audio_info(&self) -> AudioInfo {
        let name = |id: &DeviceId| {
            self.trust
                .get(*id)
                .ok()
                .flatten()
                .map_or_else(|| id.short(), |d| d.name)
        };
        let list = |m: &Mutex<HashMap<DeviceId, Peer>>| {
            AudioState::lock(m)
                .iter()
                .map(|(id, p)| AudioPeer {
                    device_id: id.to_string(),
                    name: name(id),
                    state: p.state.clone(),
                    buffered_ms: p.buffered_ms,
                })
                .collect()
        };
        AudioInfo {
            backend: self.audio.platform.name().to_string(),
            supported: self.audio.platform.name() != "unsupported",
            listening: list(&self.audio.listening),
            serving: list(&self.audio.serving),
        }
    }

    fn audio_changed(&self) {
        self.emit(Event::AudioChanged(self.audio_info()));
    }
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

// ================================================================ source side

pub async fn serve_audio(
    inner: Arc<Inner>,
    peer: DeviceId,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Result<(), AgentError> {
    let refuse = |m: &str| pb::Envelope::error(pb::ErrorCode::BadRequest, m);
    if AudioState::lock(&inner.audio.listening).contains_key(&peer) {
        write_envelope(
            &mut send,
            &refuse("this device is playing your sound; both ways at once would echo"),
        )
        .await?;
        let _ = send.finish();
        return Ok(());
    }
    let platform = inner.audio.platform.clone();
    let capture = tokio::task::spawn_blocking(move || platform.start_capture())
        .await
        .map_err(|e| AgentError::Invalid(e.to_string()))?;
    let mut capture = match capture {
        Ok(c) => c,
        Err(e) => {
            write_envelope(&mut send, &refuse(&e.to_string())).await?;
            let _ = send.finish();
            return Ok(());
        }
    };
    write_envelope(
        &mut send,
        &pb::Envelope::new(Body::AudioAccept(pb::AudioAccept {
            rate: RATE,
            channels: u32::from(CHANNELS),
            backend: inner.audio.platform.name().to_string(),
        })),
    )
    .await?;
    let (stop_tx, mut stop_rx) = watch::channel(false);
    AudioState::lock(&inner.audio.serving).insert(
        peer,
        Peer {
            state: "streaming".into(),
            buffered_ms: 0.0,
            stop: stop_tx,
        },
    );
    let _ = inner.trust.audit(Some(peer), "audio_session", "started");
    tracing::info!(peer = %peer.short(), "sending sound");
    inner.audio_changed();

    let mut check = tokio::time::interval(Duration::from_secs(1));
    let mut seq = 0u64;
    // Windows loopback delivers nothing while the computer is silent; an
    // empty chunk each second tells the listener the link is alive.
    let mut last_sent = tokio::time::Instant::now();
    let reason = loop {
        tokio::select! {
            c = capture.chunks.recv() => {
                let Some(c) = c else { break "audio capture stopped".to_string() };
                let mut pcm = Vec::with_capacity(c.len() * 2);
                for s in &c {
                    pcm.extend_from_slice(&s.to_le_bytes());
                }
                seq += 1;
                let env = pb::Envelope::new(Body::AudioChunk(pb::AudioChunk { pcm, seq, capture_us: now_us() }));
                if write_envelope(&mut send, &env).await.is_err() {
                    break "listener left".to_string();
                }
                last_sent = tokio::time::Instant::now();
            }
            env = read_envelope(&mut recv) => {
                match env {
                    Ok(e) if !matches!(e.body, Some(Body::AudioEnd(_))) => {}
                    _ => break "listener stopped".to_string(),
                }
            }
            _ = stop_rx.changed() => break "permission removed".to_string(),
            _ = check.tick() => {
                if !matches!(inner.trust.authorize(peer, Capability::Audio), Ok(Ok(_))) {
                    break "permission removed".to_string();
                }
                if last_sent.elapsed() > Duration::from_millis(900) {
                    let env = pb::Envelope::new(Body::AudioChunk(pb::AudioChunk { pcm: Vec::new(), seq, capture_us: now_us() }));
                    if write_envelope(&mut send, &env).await.is_err() {
                        break "listener left".to_string();
                    }
                    last_sent = tokio::time::Instant::now();
                }
            }
        }
    };
    let _ = write_envelope(
        &mut send,
        &pb::Envelope::new(Body::AudioEnd(pb::AudioEnd {
            reason: reason.clone(),
        })),
    )
    .await;
    let _ = send.finish();
    drop(capture);
    AudioState::lock(&inner.audio.serving).remove(&peer);
    let _ = inner
        .trust
        .audit(Some(peer), "audio_session", &format!("ended: {reason}"));
    tracing::info!(peer = %peer.short(), %reason, "stopped sending sound");
    inner.audio_changed();
    Ok(())
}

// ================================================================ listener side

/// Start or stop playing `peer`'s sound here, and remember the choice.
pub async fn set_listening(inner: &Arc<Inner>, peer: DeviceId, on: bool) -> Result<(), AgentError> {
    if on && !inner.trust.is_trusted(peer)? {
        return Err(AgentError::NotPaired(peer.short()));
    }
    {
        let mut cfg = inner.config.write().unwrap_or_else(|e| e.into_inner());
        let id = peer.to_string();
        cfg.audio.listen.retain(|d| *d != id);
        if on {
            cfg.audio.listen.push(id);
        }
        cfg.save(&inner.paths.config_file())?;
    }
    if on {
        start_listener(inner, peer);
    } else if let Some(p) = AudioState::lock(&inner.audio.listening).remove(&peer) {
        let _ = p.stop.send(true);
    }
    inner.audio_changed();
    Ok(())
}

/// Resume listening to the devices saved in the config.
pub fn resume(inner: &Arc<Inner>) {
    let ids: Vec<DeviceId> = inner
        .cfg()
        .audio
        .listen
        .iter()
        .filter_map(|d| d.parse().ok())
        .collect();
    for id in ids {
        start_listener(inner, id);
    }
}

fn start_listener(inner: &Arc<Inner>, peer: DeviceId) {
    let mut map = AudioState::lock(&inner.audio.listening);
    if map.contains_key(&peer) {
        return;
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    map.insert(
        peer,
        Peer {
            state: "connecting".into(),
            buffered_ms: 0.0,
            stop: stop_tx,
        },
    );
    drop(map);
    tokio::spawn(listen_loop(inner.clone(), peer, stop_rx));
}

async fn listen_loop(inner: Arc<Inner>, peer: DeviceId, mut stop: watch::Receiver<bool>) {
    loop {
        let result = tokio::select! {
            r = listen_once(&inner, peer) => r,
            _ = stop.changed() => return,
        };
        let state = match result {
            Ok(reason) => format!("stopped: {reason}"),
            Err(e) => e.to_string(),
        };
        set_state(&inner.audio.listening, peer, &state, 0.0);
        inner.audio_changed();
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            _ = stop.changed() => return,
        }
        if *stop.borrow() {
            return;
        }
        set_state(&inner.audio.listening, peer, "connecting", 0.0);
    }
}

/// One session. `Ok(reason)` when the source ended it.
async fn listen_once(inner: &Arc<Inner>, peer: DeviceId) -> Result<String, AgentError> {
    let conn = crate::connections::connect_to(inner, peer).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    write_envelope(
        &mut send,
        &pb::Envelope::new(Body::AudioOpen(pb::AudioOpen {})),
    )
    .await?;
    let env = tokio::time::timeout(Duration::from_secs(15), read_envelope(&mut recv))
        .await
        .map_err(|_| AgentError::Timeout("sound"))??;
    match env.body {
        Some(Body::AudioAccept(a)) if a.rate == RATE && a.channels == u32::from(CHANNELS) => {}
        Some(Body::AudioAccept(a)) => {
            return Err(AgentError::Invalid(format!(
                "unsupported format {} Hz × {}",
                a.rate, a.channels
            )));
        }
        Some(Body::Error(e)) => {
            return Err(AgentError::Peer {
                code: pb::ErrorCode::try_from(e.code).unwrap_or(pb::ErrorCode::Unspecified),
                message: e.message,
            });
        }
        _ => return Err(AgentError::Invalid("bad reply to sound request".into())),
    }
    let platform = inner.audio.platform.clone();
    let playback = tokio::task::spawn_blocking(move || platform.start_playback())
        .await
        .map_err(|e| AgentError::Invalid(e.to_string()))?
        .map_err(|e| AgentError::Invalid(e.to_string()))?;
    set_state(&inner.audio.listening, peer, "playing", 0.0);
    let _ = inner.trust.audit(Some(peer), "audio_listen", "started");
    inner.audio_changed();
    let mut samples = Vec::with_capacity(CHUNK_SAMPLES);
    let mut last_report = tokio::time::Instant::now();
    let reason = loop {
        let env = match tokio::time::timeout(Duration::from_secs(5), read_envelope(&mut recv)).await
        {
            Ok(Ok(e)) => e,
            Ok(Err(e)) => break format!("link lost: {e}"),
            Err(_) => break "no sound for 5 s".to_string(),
        };
        match env.body {
            Some(Body::AudioChunk(c)) => {
                if c.pcm.is_empty() {
                    continue;
                }
                samples.clear();
                samples.extend(
                    c.pcm
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| i16::from_le_bytes(*b)),
                );
                // Whole frames only.
                samples.truncate(samples.len() - samples.len() % usize::from(CHANNELS));
                playback.push(&samples);
                if last_report.elapsed() > Duration::from_secs(1) {
                    last_report = tokio::time::Instant::now();
                    set_state(
                        &inner.audio.listening,
                        peer,
                        "playing",
                        playback.buffered_ms(),
                    );
                }
            }
            Some(Body::AudioEnd(e)) => break e.reason,
            _ => {}
        }
    };
    let _ = write_envelope(
        &mut send,
        &pb::Envelope::new(Body::AudioEnd(pb::AudioEnd {
            reason: "stopped".into(),
        })),
    )
    .await;
    let _ = send.finish();
    Ok(reason)
}
