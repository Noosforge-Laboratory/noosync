//! `noosync view`: watch a device's screen headless and measure it.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use noosync_core::Paths;
use noosync_ipc::{AttachRequest, Client};
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use noosync_screen::VideoDecoder;

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

pub async fn run(
    paths: &Paths,
    device_id: &str,
    name: &str,
    seconds: u64,
    fps: Option<u32>,
    kbps: Option<u32>,
    json: bool,
) -> Result<()> {
    let io = Client::attach(
        paths,
        AttachRequest::RemoteView {
            device_id: device_id.to_string(),
            control: false,
            max_fps: fps,
            bitrate_kbps: kbps,
        },
    )
    .await?;
    let (mut rx, mut tx) = (io.reader, io.writer);
    if !json {
        eprintln!("Asking {name} to share its screen (it may ask its user first)...");
    }
    let accept = loop {
        match read_envelope(&mut rx).await?.body {
            Some(Body::RemoteAccept(a)) => break a,
            Some(Body::Error(e)) => bail!("{name} refused: {}", e.message),
            Some(_) => {}
            None => bail!("session closed"),
        }
    };
    if !json {
        eprintln!(
            "Connected: {} display(s){}",
            accept.displays.len(),
            if accept.note.is_empty() {
                String::new()
            } else {
                format!(" ({})", accept.note)
            }
        );
    }

    let mut dec = VideoDecoder::new()?;
    let mut rgba = Vec::new();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let (mut frames, mut bytes, mut keyframes) = (0u64, 0u64, 0u64);
    let mut decode_ms = Vec::new();
    let mut size = (0, 0);
    let mut host = Vec::new();
    let mut first_frame: Option<Duration> = None;
    while Instant::now() < deadline {
        let env = match tokio::time::timeout_at(deadline.into(), read_envelope(&mut rx)).await {
            Ok(r) => r?,
            Err(_) => break,
        };
        match env.body {
            Some(Body::VideoFrame(f)) => {
                first_frame.get_or_insert_with(|| start.elapsed());
                bytes += f.data.len() as u64;
                keyframes += u64::from(f.keyframe);
                let t = Instant::now();
                if let Some(s) = dec.decode(&f.data, &mut rgba)? {
                    size = s;
                    frames += 1;
                    decode_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                }
                write_envelope(
                    &mut tx,
                    &pb::Envelope::new(Body::RemoteAck(pb::RemoteAck {
                        seq: f.seq,
                        capture_us: f.capture_us,
                    })),
                )
                .await?;
            }
            Some(Body::RemoteStats(s)) => {
                if !json {
                    eprintln!(
                        "host: {:5.1} fps {:8.0} kbit/s  encode {:5.1} ms  capture->decoded->ack {:6.1} ms",
                        s.fps, s.kbps, s.encode_ms, s.latency_ms
                    );
                }
                host.push(s);
            }
            Some(Body::Error(e)) => bail!("{}", e.message),
            Some(Body::RemoteEnd(e)) => bail!("ended: {}", e.reason),
            Some(_) => {}
            None => break,
        }
    }
    let _ = write_envelope(
        &mut tx,
        &pb::Envelope::new(Body::RemoteEnd(pb::RemoteEnd {
            reason: "measurement done".into(),
        })),
    )
    .await;
    let secs = start.elapsed().as_secs_f64();
    let mut lat: Vec<f64> = host
        .iter()
        .filter(|s| s.latency_ms > 0.0)
        .map(|s| f64::from(s.latency_ms))
        .collect();
    let mut enc: Vec<f64> = host.iter().map(|s| f64::from(s.encode_ms)).collect();
    let report = serde_json::json!({
        "device": name,
        "seconds": secs,
        "width": size.0,
        "height": size.1,
        "frames": frames,
        "keyframes": keyframes,
        "fps": frames as f64 / secs,
        "mbit_per_s": bytes as f64 * 8.0 / secs / 1e6,
        "first_frame_ms": first_frame.map(|d| d.as_secs_f64() * 1000.0),
        "decode_ms_p50": pct(&mut decode_ms.clone(), 0.5),
        "decode_ms_p95": pct(&mut decode_ms, 0.95),
        "host_encode_ms_p50": pct(&mut enc, 0.5),
        "latency_ms_p50": pct(&mut lat.clone(), 0.5),
        "latency_ms_p95": pct(&mut lat, 0.95),
    });
    if json {
        println!("{report:#}");
    } else {
        println!(
            "{name}: {}x{} {frames} frames in {secs:.1} s = {:.1} fps, {:.2} Mbit/s, decode p50 {:.2} ms / p95 {:.2} ms, \
             capture->decoded->ack p50 {:.1} ms / p95 {:.1} ms (host-reported)",
            size.0,
            size.1,
            report["fps"].as_f64().unwrap_or(0.0),
            report["mbit_per_s"].as_f64().unwrap_or(0.0),
            report["decode_ms_p50"].as_f64().unwrap_or(0.0),
            report["decode_ms_p95"].as_f64().unwrap_or(0.0),
            report["latency_ms_p50"].as_f64().unwrap_or(0.0),
            report["latency_ms_p95"].as_f64().unwrap_or(0.0),
        );
    }
    Ok(())
}
