//! Measure BGRA->I420 conversion, H.264 encode and decode on synthetic frames.
//! `codec_bench [width height frames bitrate_mbps]`
#![allow(clippy::unwrap_used, clippy::print_stdout)]
use std::time::{Duration, Instant};

use noosync_screen::{
    EncodeSettings, ScreenPlatform, ScreenSettings, TestPattern, VideoDecoder, VideoEncoder,
};

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p) as usize]
}

#[tokio::main]
async fn main() {
    let a: Vec<u32> = std::env::args()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    let (w, h, n, mbps) = (
        *a.first().unwrap_or(&1920),
        *a.get(1).unwrap_or(&1080),
        *a.get(2).unwrap_or(&300),
        *a.get(3).unwrap_or(&8),
    );
    let src = TestPattern {
        width: w,
        height: h,
    };
    let mut hdl = src
        .start(ScreenSettings {
            max_fps: 60.0,
            monitor: None,
        })
        .unwrap();
    let mut enc = VideoEncoder::new(
        w,
        h,
        EncodeSettings {
            bitrate_bps: mbps * 1_000_000,
            max_fps: 60.0,
            keyframe_secs: 10,
        },
    )
    .unwrap();
    let mut dec = VideoDecoder::new().unwrap();
    let (mut et, mut dt, mut bytes, mut pkts) = (Vec::new(), Vec::new(), 0usize, 0usize);
    let mut rgba = Vec::new();
    let t0 = Instant::now();
    for _ in 0..n {
        hdl.frames.changed().await.unwrap();
        let f = hdl.frames.borrow_and_update().clone().unwrap();
        let t = Instant::now();
        let p = enc.encode(&f).unwrap();
        et.push(t.elapsed().as_secs_f64() * 1e3);
        if let Some(p) = p {
            bytes += p.data.len();
            pkts += 1;
            let t = Instant::now();
            dec.decode(&p.data, &mut rgba).unwrap();
            dt.push(t.elapsed().as_secs_f64() * 1e3);
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    let f = hdl.frames.borrow().clone().unwrap();
    let mut out = noosync_screen::convert::I420::new(w as usize, h as usize);
    let mut ct = Vec::new();
    for _ in 0..100 {
        let t = Instant::now();
        noosync_screen::convert::bgra_to_i420(&f.data, w as usize, h as usize, f.stride, &mut out);
        ct.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("convert only p50 {:.2} ms", pct(&mut ct, 0.5));
    let mut rt = Vec::new();
    for _ in 0..30 {
        let p = {
            enc.request_keyframe();
            enc.encode(&f).unwrap().unwrap()
        };
        let t = Instant::now();
        dec.decode(&p.data, &mut rgba).unwrap();
        rt.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("decode keyframe incl. rgba p50 {:.2} ms", pct(&mut rt, 0.5));
    println!(
        "{w}x{h} {n} frames in {secs:.1}s: convert+encode p50 {:.2} ms p95 {:.2} ms | decode p50 {:.2} ms p95 {:.2} ms | {pkts} packets, {:.2} Mbit/s",
        pct(&mut et.clone(), 0.5),
        pct(&mut et, 0.95),
        pct(&mut dt.clone(), 0.5),
        pct(&mut dt, 0.95),
        bytes as f64 * 8.0 / secs / 1e6
    );
    let _ = Duration::ZERO;
}

#[allow(dead_code)]
fn convert_only() {}
