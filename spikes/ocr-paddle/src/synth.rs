//! Scan simulation for synthetic test pages (spike tooling, not part of the
//! engine): rotation, contrast loss, blur and sensor noise, with the ground
//! truth quads rotated along so evaluation stays exact. JPEG artifacts come
//! from encoding the result.

use image::{Rgb, RgbImage};

use crate::engine::ImageView;
use crate::eval::GroundTruth;
use crate::imgops::sample_bgr;

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub angle_deg: f32,
    pub blur_sigma: f32,
    /// Standard deviation of the per-pixel noise, in 8-bit levels.
    pub noise: f32,
    /// Darkest and brightest output level: scanned ink is never black and
    /// paper never pure white.
    pub levels: (u8, u8),
    pub seed: u64,
}

pub fn simulate_scan(src: &RgbImage, gt: &mut GroundTruth, o: &ScanOptions) -> RgbImage {
    let (w, h) = src.dimensions();
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let (sin, cos) = o.angle_deg.to_radians().sin_cos();
    let view = ImageView::rgb(src.as_raw(), w, h);
    let (lo, hi) = (o.levels.0 as f32, o.levels.1 as f32);

    // Inverse-map every output pixel into the source page; outside is paper.
    let mut out = RgbImage::new(w, h);
    for (x, y, px) in out.enumerate_pixels_mut() {
        let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
        let sx = cos * dx + sin * dy + cx;
        let sy = -sin * dx + cos * dy + cy;
        let bgr = if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
            [255.0; 3]
        } else {
            sample_bgr(&view, sx, sy)
        };
        let lv = |v: f32| (lo + v * (hi - lo) / 255.0) as u8;
        *px = Rgb([lv(bgr[2]), lv(bgr[1]), lv(bgr[0])]);
    }

    let rotate = |p: [f32; 2]| {
        let (dx, dy) = (p[0] - cx, p[1] - cy);
        [cos * dx - sin * dy + cx, sin * dx + cos * dy + cy]
    };
    for line in &mut gt.lines {
        line.quad = line.quad.map(rotate);
        for word in &mut line.words {
            word.quad = word.quad.map(rotate);
        }
    }

    let mut out = if o.blur_sigma > 0.0 { image::imageops::blur(&out, o.blur_sigma) } else { out };

    if o.noise > 0.0 {
        let mut rng = XorShift(o.seed | 1);
        for px in out.pixels_mut() {
            // Sum of uniforms ~ Gaussian; the same offset on all channels
            // mimics luminance noise of a scanner sensor.
            let n = (rng.unit() + rng.unit() + rng.unit() + rng.unit() - 2.0) * o.noise * 1.73;
            for c in px.0.iter_mut() {
                *c = (*c as f32 + n).clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

struct XorShift(u64);

impl XorShift {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}
