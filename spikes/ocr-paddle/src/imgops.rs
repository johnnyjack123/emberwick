//! Pixel sampling straight from the caller's buffer into normalized model
//! input tensors. Resizing, cropping, perspective correction and
//! normalization happen in one pass, so no intermediate images are allocated.

use crate::engine::{ImageView, Point};
use crate::geom::SquareToQuad;

/// Bilinear sample at a continuous position where pixel (i, j) covers
/// [i, i+1) x [j, j+1), i.e. its center is at (i + 0.5, j + 0.5). This is
/// the same convention as OpenCV's `INTER_LINEAR` resize, which the models
/// were trained with. Returns `[b, g, r]` in 0..=255.
#[inline]
pub fn sample_bgr(img: &ImageView<'_>, x: f32, y: f32) -> [f32; 3] {
    let fx = (x - 0.5).clamp(0.0, (img.width - 1) as f32);
    let fy = (y - 0.5).clamp(0.0, (img.height - 1) as f32);
    let x0 = fx as u32;
    let y0 = fy as u32;
    let x1 = (x0 + 1).min(img.width - 1);
    let y1 = (y0 + 1).min(img.height - 1);
    let (ax, ay) = (fx - x0 as f32, fy - y0 as f32);
    let p00 = img.bgr(x0, y0);
    let p10 = img.bgr(x1, y0);
    let p01 = img.bgr(x0, y1);
    let p11 = img.bgr(x1, y1);
    let mut out = [0.0; 3];
    for c in 0..3 {
        let top = p00[c] as f32 + (p10[c] as f32 - p00[c] as f32) * ax;
        let bot = p01[c] as f32 + (p11[c] as f32 - p01[c] as f32) * ax;
        out[c] = top + (bot - top) * ay;
    }
    out
}

/// Per-channel affine normalization `(v/255 - mean) / std`, in BGR order.
#[derive(Clone, Copy, Debug)]
pub struct Normalize {
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

impl Normalize {
    /// ImageNet statistics, applied to BGR channels exactly as PaddleOCR's
    /// `NormalizeImage` does (it never swaps to RGB first).
    pub const DET: Normalize = Normalize { mean: [0.485, 0.456, 0.406], std: [0.229, 0.224, 0.225] };
    /// Recognition maps pixels to [-1, 1].
    pub const REC: Normalize = Normalize { mean: [0.5; 3], std: [0.5; 3] };

    #[inline]
    fn apply(&self, bgr: [f32; 3]) -> [f32; 3] {
        let mut o = [0.0; 3];
        for c in 0..3 {
            o[c] = (bgr[c] / 255.0 - self.mean[c]) / self.std[c];
        }
        o
    }
}

/// Resizes the whole image to `out_w` x `out_h` and writes rows `rows` of
/// the result as a normalized 1x3xRxW tensor into `out` (which must hold
/// 3 * out_w * rows.len() floats). Rendering only a row range lets the
/// detector run on horizontal strips of the resized image without ever
/// materializing the full-size tensor.
pub fn resize_to_chw(
    img: &ImageView<'_>,
    out_w: usize,
    out_h: usize,
    rows: std::ops::Range<usize>,
    norm: Normalize,
    out: &mut [f32],
) {
    let plane = out_w * rows.len();
    assert!(out.len() >= 3 * plane);
    let (b, rest) = out.split_at_mut(plane);
    let (g, r) = rest.split_at_mut(plane);
    let same_size = out_w == img.width as usize && out_h == img.height as usize;
    let sx = img.width as f32 / out_w as f32;
    let sy = img.height as f32 / out_h as f32;
    for (ry, oy) in rows.enumerate() {
        let y = (oy as f32 + 0.5) * sy;
        let row = ry * out_w;
        for ox in 0..out_w {
            let px = if same_size {
                let p = img.bgr(ox as u32, oy as u32);
                [p[0] as f32, p[1] as f32, p[2] as f32]
            } else {
                sample_bgr(img, (ox as f32 + 0.5) * sx, y)
            };
            let n = norm.apply(px);
            b[row + ox] = n[0];
            g[row + ox] = n[1];
            r[row + ox] = n[2];
        }
    }
}

/// Samples the image region under `map` (unit square -> quad) into a
/// `dst_w` x `dst_h` area at the left of a CHW tensor slot of width
/// `slot_w`. The remaining columns are left untouched (callers pre-fill the
/// padding).
///
/// When the quad is much larger than the destination (e.g. 300 dpi scans),
/// plain bilinear sampling aliases thin strokes away, so we average a small
/// grid of sub-samples per output pixel.
pub fn sample_quad_to_chw(
    img: &ImageView<'_>,
    map: &SquareToQuad,
    (src_w, src_h): (f32, f32),
    (dst_w, dst_h): (usize, usize),
    slot_w: usize,
    norm: Normalize,
    out: &mut [f32],
) {
    let plane = slot_w * dst_h;
    let (b, rest) = out.split_at_mut(plane);
    let (g, r) = rest.split_at_mut(plane);
    let ss_x = ((src_w / dst_w as f32).ceil() as usize).clamp(1, 4);
    let ss_y = ((src_h / dst_h as f32).ceil() as usize).clamp(1, 4);
    let inv = 1.0 / (ss_x * ss_y) as f32;
    for oy in 0..dst_h {
        for ox in 0..dst_w {
            let mut acc = [0.0f32; 3];
            for sy in 0..ss_y {
                let v = (oy as f64 + (sy as f64 + 0.5) / ss_y as f64) / dst_h as f64;
                for sx in 0..ss_x {
                    let u = (ox as f64 + (sx as f64 + 0.5) / ss_x as f64) / dst_w as f64;
                    let (x, y) = map.map(u, v);
                    let p = sample_bgr(img, x as f32, y as f32);
                    acc[0] += p[0];
                    acc[1] += p[1];
                    acc[2] += p[2];
                }
            }
            let n = norm.apply([acc[0] * inv, acc[1] * inv, acc[2] * inv]);
            let i = oy * slot_w + ox;
            b[i] = n[0];
            g[i] = n[1];
            r[i] = n[2];
        }
    }
}

/// Side lengths of a quad as (width, height), taking the longer of each pair
/// of opposite edges like PaddleOCR's `get_rotate_crop_image`.
pub fn quad_size(q: &[Point; 4]) -> (f32, f32) {
    let w = q[0].dist(q[1]).max(q[3].dist(q[2]));
    let h = q[0].dist(q[3]).max(q[1].dist(q[2]));
    (w, h)
}
