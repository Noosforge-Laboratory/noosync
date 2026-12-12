//! H.264 via OpenH264 (compiled from its BSD-licensed source).
//!
//! Real-time camera mode is used: measured on the development laptop it
//! encodes 1080p in ~9 ms per frame on one thread, while OpenH264's
//! "screen content" mode took ~32 ms (too slow for 60 fps).

use openh264::OpenH264API;
use openh264::decoder::Decoder;
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod,
    RateControlMode, UsageType,
};
use openh264::formats::YUVSource;

use crate::convert::{I420, bgra_to_i420};
use crate::{Frame, ScreenError};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncodeSettings {
    pub bitrate_bps: u32,
    pub max_fps: f32,
    /// Seconds between forced key frames (a receiver can always join).
    pub keyframe_secs: u32,
}

impl Default for EncodeSettings {
    fn default() -> Self {
        Self {
            bitrate_bps: 8_000_000,
            max_fps: 60.0,
            keyframe_secs: 10,
        }
    }
}

/// One encoded access unit (Annex B byte stream).
#[derive(Debug, Clone)]
pub struct Packet {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
    pub seq: u64,
    /// When the source frame was captured.
    pub captured: std::time::Instant,
}

pub struct VideoEncoder {
    enc: Encoder,
    settings: EncodeSettings,
    yuv: I420,
    force_key: bool,
}

impl VideoEncoder {
    pub fn new(width: u32, height: u32, settings: EncodeSettings) -> Result<Self, ScreenError> {
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(settings.bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(settings.max_fps))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .complexity(Complexity::Low)
            .skip_frames(true)
            .intra_frame_period(IntraFramePeriod::from_num_frames(
                (settings.max_fps.max(1.0) as u32).saturating_mul(settings.keyframe_secs.max(1)),
            ))
            .num_threads(1);
        let enc = Encoder::with_api_config(OpenH264API::from_source(), cfg)
            .map_err(|e| ScreenError::Codec(e.to_string()))?;
        Ok(Self {
            enc,
            settings,
            yuv: I420::new(width as usize, height as usize),
            force_key: true,
        })
    }

    pub fn settings(&self) -> EncodeSettings {
        self.settings
    }

    /// Encoded size (even dimensions).
    pub fn dimensions(&self) -> (u32, u32) {
        (self.yuv.width as u32, self.yuv.height as u32)
    }

    pub fn request_keyframe(&mut self) {
        self.force_key = true;
    }

    /// Encode a frame. Returns `None` when the rate controller skipped it.
    /// The frame must have the size the encoder was created with.
    pub fn encode(&mut self, frame: &Frame) -> Result<Option<Packet>, ScreenError> {
        let (w, h) = self.dimensions();
        if frame.width & !1 != w || frame.height & !1 != h {
            return Err(ScreenError::Codec("frame size changed".into()));
        }
        bgra_to_i420(
            &frame.data,
            frame.width as usize,
            frame.height as usize,
            frame.stride,
            &mut self.yuv,
        );
        if self.force_key {
            self.enc.force_intra_frame();
            self.force_key = false;
        }
        let bs = self
            .enc
            .encode(&self.yuv)
            .map_err(|e| ScreenError::Codec(e.to_string()))?;
        let kind = bs.frame_type();
        if matches!(kind, FrameType::Skip | FrameType::Invalid) {
            return Ok(None);
        }
        let data = bs.to_vec();
        if data.is_empty() {
            return Ok(None);
        }
        Ok(Some(Packet {
            data,
            keyframe: matches!(kind, FrameType::IDR | FrameType::I),
            width: w,
            height: h,
            seq: frame.seq,
            captured: frame.captured,
        }))
    }
}

/// Decodes packets into RGBA.
pub struct VideoDecoder {
    dec: Decoder,
}

impl VideoDecoder {
    pub fn new() -> Result<Self, ScreenError> {
        let dec = Decoder::new().map_err(|e| ScreenError::Codec(e.to_string()))?;
        Ok(Self { dec })
    }

    /// Decode one packet into `rgba` (resized as needed). Returns the image
    /// size when a picture was produced.
    pub fn decode(
        &mut self,
        data: &[u8],
        rgba: &mut Vec<u8>,
    ) -> Result<Option<(u32, u32)>, ScreenError> {
        let Some(img) = self
            .dec
            .decode(data)
            .map_err(|e| ScreenError::Codec(e.to_string()))?
        else {
            return Ok(None);
        };
        let (w, h) = img.dimensions();
        rgba.resize(w * h * 4, 0);
        img.write_rgba8(rgba);
        Ok(Some((w as u32, h as u32)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;

    fn frame(w: u32, h: u32, seq: u64, bgra: [u8; 4]) -> Frame {
        Frame {
            width: w,
            height: h,
            stride: w as usize * 4,
            data: Arc::new(bgra.repeat((w * h) as usize)),
            captured: Instant::now(),
            seq,
        }
    }

    #[test]
    fn round_trip_keeps_colour_and_size() {
        let mut enc = VideoEncoder::new(320, 240, EncodeSettings::default()).unwrap();
        let mut dec = VideoDecoder::new().unwrap();
        let mut rgba = Vec::new();
        let mut decoded = None;
        for seq in 0..5 {
            if let Some(p) = enc.encode(&frame(320, 240, seq, [0, 0, 255, 255])).unwrap() {
                if seq == 0 {
                    assert!(p.keyframe);
                }
                if let Some(size) = dec.decode(&p.data, &mut rgba).unwrap() {
                    decoded = Some(size);
                }
            }
        }
        assert_eq!(decoded, Some((320, 240)));
        // Mid-image pixel is (close to) red.
        let i = (120 * 320 + 160) * 4;
        assert!(
            rgba[i] > 200 && rgba[i + 1] < 40 && rgba[i + 2] < 40,
            "{:?}",
            &rgba[i..i + 4]
        );
    }

    #[test]
    fn size_change_is_rejected() {
        let mut enc = VideoEncoder::new(320, 240, EncodeSettings::default()).unwrap();
        assert!(enc.encode(&frame(640, 480, 0, [0; 4])).is_err());
    }

    #[test]
    fn keyframe_on_request() {
        let mut enc = VideoEncoder::new(160, 120, EncodeSettings::default()).unwrap();
        let mut keys = Vec::new();
        for seq in 0..6 {
            if seq == 4 {
                enc.request_keyframe();
            }
            let colour = [(seq * 40) as u8, 0, 0, 255];
            if let Some(p) = enc.encode(&frame(160, 120, seq, colour)).unwrap() {
                keys.push((seq, p.keyframe));
            }
        }
        assert!(keys.contains(&(0, true)));
        assert!(keys.contains(&(4, true)), "{keys:?}");
        assert!(keys.iter().any(|(s, k)| *s != 0 && *s != 4 && !k));
    }
}
