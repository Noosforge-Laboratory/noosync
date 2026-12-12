//! `audio_probe loop`: play a quiet 440 Hz tone for 1.5 s on this computer
//! while capturing its own output, and report what came back.
//! `audio_probe capture`: report capture levels for 5 s.

use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    let p = noosync_audio::platform();
    println!("backend: {}", p.name());
    let mode = std::env::args().nth(1).unwrap_or_default();
    let mut cap = match p.start_capture() {
        Ok(c) => c,
        Err(e) => return println!("capture failed: {e}"),
    };
    let play = if mode == "loop" {
        match p.start_playback() {
            Ok(pl) => Some(pl),
            Err(e) => return println!("playback failed: {e}"),
        }
    } else {
        None
    };
    let start = Instant::now();
    let secs = if mode == "loop" { 1.5 } else { 5.0 };
    let (mut chunks, mut peak, mut crossings, mut prev) = (0u64, 0i16, 0u64, 0i16);
    let mut phase = 0.0f32;
    let step = 440.0 * std::f32::consts::TAU / noosync_audio::RATE as f32;
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    while start.elapsed().as_secs_f32() < secs {
        tokio::select! {
            _ = tick.tick(), if play.is_some() => {
                let mut c = Vec::with_capacity(noosync_audio::CHUNK_SAMPLES);
                for _ in 0..noosync_audio::CHUNK_FRAMES {
                    let v = noosync_audio::f32_to_i16(phase.sin() * 0.05);
                    c.push(v);
                    c.push(v);
                    phase = (phase + step) % std::f32::consts::TAU;
                }
                if let Some(pl) = &play { pl.push(&c); }
            }
            c = cap.chunks.recv() => {
                let Some(c) = c else { break };
                chunks += 1;
                if start.elapsed() > Duration::from_millis(500) {
                    for f in c.chunks(2) {
                        peak = peak.max(f[0].saturating_abs());
                        if (prev < 0) != (f[0] < 0) { crossings += 1; }
                        prev = f[0];
                    }
                }
            }
        }
    }
    let measured = start.elapsed().as_secs_f32() - 0.5;
    println!(
        "captured {chunks} chunks of 10 ms in {:.1} s; after 0.5 s: peak {:.3}, ~{:.0} Hz",
        start.elapsed().as_secs_f32(),
        f32::from(peak) / 32768.0,
        crossings as f32 / 2.0 / measured
    );
    if let Some(pl) = play {
        println!(
            "playback buffer {:.0} ms, trims/underruns {:?}",
            pl.buffered_ms(),
            pl.counters()
        );
    }
}
