//! BGRA -> I420 (BT.601, limited range).
//!
//! Odd widths/heights are cropped by one pixel (H.264 4:2:0 needs even
//! sizes).

/// A planar 4:2:0 image owning its planes.
#[derive(Debug, Clone, Default)]
pub struct I420 {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl I420 {
    pub fn new(width: usize, height: usize) -> Self {
        let (w, h) = (width & !1, height & !1);
        Self {
            width: w,
            height: h,
            y: vec![0; w * h],
            u: vec![0; w * h / 4],
            v: vec![0; w * h / 4],
        }
    }
}

impl openh264::formats::YUVSource for I420 {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.u
    }
    fn v(&self) -> &[u8] {
        &self.v
    }
}

/// Convert BGRA (`stride` bytes per row) into `out`, which must have been
/// created with the same width/height. Uses the SIMD `yuv` crate (AVX2/SSE
/// on x86); invalid input leaves `out` unchanged.
pub fn bgra_to_i420(src: &[u8], width: usize, height: usize, stride: usize, out: &mut I420) {
    let (w, h) = (width & !1, height & !1);
    if out.width != w || out.height != h || w == 0 || h == 0 {
        return;
    }
    if src.len() < stride * (h - 1) + w * 4 {
        return;
    }
    let mut img = yuv::YuvPlanarImageMut {
        y_plane: yuv::BufferStoreMut::Borrowed(&mut out.y),
        y_stride: w as u32,
        u_plane: yuv::BufferStoreMut::Borrowed(&mut out.u),
        u_stride: (w / 2) as u32,
        v_plane: yuv::BufferStoreMut::Borrowed(&mut out.v),
        v_stride: (w / 2) as u32,
        width: w as u32,
        height: h as u32,
    };
    let _ = yuv::bgra_to_yuv420(
        &mut img,
        src,
        stride as u32,
        yuv::YuvRange::Limited,
        yuv::YuvStandardMatrix::Bt601,
        yuv::YuvConversionMode::Balanced,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, bgra: [u8; 4]) -> Vec<u8> {
        bgra.repeat(w * h)
    }

    #[test]
    fn known_colours() {
        for (bgra, (y, u, v)) in [
            ([0, 0, 0, 255], (16, 128, 128)),
            ([255, 255, 255, 255], (235, 128, 128)),
            ([0, 0, 255, 255], (82, 90, 240)),  // red
            ([255, 0, 0, 255], (41, 240, 110)), // blue
        ] {
            let mut out = I420::new(4, 4);
            bgra_to_i420(&solid(4, 4, bgra), 4, 4, 16, &mut out);
            assert!(
                out.y.iter().all(|p| (i32::from(*p) - y).abs() <= 1),
                "{bgra:?} y={:?}",
                out.y[0]
            );
            assert!(
                (i32::from(out.u[0]) - u).abs() <= 1,
                "{bgra:?} u={}",
                out.u[0]
            );
            assert!(
                (i32::from(out.v[0]) - v).abs() <= 1,
                "{bgra:?} v={}",
                out.v[0]
            );
        }
    }

    #[test]
    fn odd_sizes_and_padded_stride() {
        // 5x3 image, stride 32 bytes (padding), cropped to 4x2.
        let mut src = vec![0u8; 32 * 3];
        for row in 0..3 {
            for x in 0..5 {
                src[row * 32 + x * 4..row * 32 + x * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let mut out = I420::new(5, 3);
        assert_eq!((out.width, out.height), (4, 2));
        bgra_to_i420(&src, 5, 3, 32, &mut out);
        assert!(out.y.iter().all(|p| *p == 235));
    }

    #[test]
    fn short_buffer_is_ignored() {
        let mut out = I420::new(4, 4);
        bgra_to_i420(&[0u8; 10], 4, 4, 16, &mut out);
        assert!(out.y.iter().all(|p| *p == 0));
    }
}
