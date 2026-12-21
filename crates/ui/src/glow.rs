//! Reduced-resolution glow layer.
//!
//! Glows are just blurred colourful strokes. Blurring at full resolution every
//! frame would be wasteful (5 MP at 2880x1800), so the strokes are drawn into a
//! bitmap with a fraction of the pixels, blurred there and stretched back with
//! linear filtering. Because the result is blurry anyway the upscale is invisible.
//! The trick is the bitmap DPI: it is chosen so that the layer covers the same
//! DIP extent as the screen, so callers keep drawing in screen DIP coordinates.

use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::core::Result;
use windows_numerics::Matrix3x2;

use crate::gfx::{Gfx, get_transform, set_f32};

pub struct GlowLayer {
    pub src: ID2D1Bitmap1,
    pub blurred: ID2D1Bitmap1,
    blur: ID2D1Effect,
    layer_dpi: f32,
    saved_target: Option<ID2D1Image>,
    saved_dpi: (f32, f32),
    saved_tf: Matrix3x2,
    sigma: f32,
}

impl GlowLayer {
    /// `px_w/px_h`: physical size of the area the glow covers; `dpi`: its DPI;
    /// `factor`: resolution factor of the layer (0.25 = quarter resolution).
    pub fn new(
        gfx: &Gfx,
        px_w: u32,
        px_h: u32,
        dpi: f32,
        factor: f32,
        sigma_dip: f32,
    ) -> Result<Self> {
        let w = (px_w as f32 * factor).ceil() as u32;
        let h = (px_h as f32 * factor).ceil() as u32;
        let layer_dpi = dpi * factor;
        let src = gfx.create_target_bitmap(w, h, layer_dpi)?;
        let blurred = gfx.create_target_bitmap(w, h, layer_dpi)?;
        let blur = gfx.gaussian_blur(sigma_dip, false)?;
        unsafe { blur.SetInput(0, &src, true) };
        Ok(Self {
            src,
            blurred,
            blur,
            layer_dpi,
            saved_target: None,
            saved_dpi: (96.0, 96.0),
            saved_tf: Matrix3x2::identity(),
            sigma: sigma_dip,
        })
    }

    pub fn set_sigma(&mut self, sigma_dip: f32) {
        if (sigma_dip - self.sigma).abs() > 0.01 {
            let _ = set_f32(
                &self.blur,
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                sigma_dip,
            );
            self.sigma = sigma_dip;
        }
    }

    /// Redirects drawing into the layer. Must be paired with `end`.
    pub fn begin(&mut self, gfx: &Gfx) -> Result<()> {
        unsafe {
            let dc = &gfx.dc;
            self.saved_target = dc.GetTarget().ok();
            let (mut x, mut y) = (0.0, 0.0);
            dc.GetDpi(&mut x, &mut y);
            self.saved_dpi = (x, y);
            self.saved_tf = get_transform(dc);
            dc.SetTarget(&self.src);
            dc.SetDpi(self.layer_dpi, self.layer_dpi);
            dc.SetTransform(&Matrix3x2::identity());
            dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            Ok(())
        }
    }

    /// Blurs what was drawn since `begin` and restores the previous target.
    pub fn end(&mut self, gfx: &Gfx) -> Result<()> {
        unsafe {
            let dc = &gfx.dc;
            dc.SetTarget(&self.blurred);
            dc.SetTransform(&Matrix3x2::identity());
            dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            dc.DrawImage(
                &self.blur.GetOutput()?,
                None,
                None,
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            if let Some(t) = self.saved_target.take() {
                dc.SetTarget(&t);
            }
            dc.SetDpi(self.saved_dpi.0, self.saved_dpi.1);
            dc.SetTransform(&self.saved_tf);
            Ok(())
        }
    }

    /// Stretches the blurred layer over `dest` (DIPs) on the current target.
    pub fn composite(&self, gfx: &Gfx, dest: D2D_RECT_F, opacity: f32) {
        unsafe {
            gfx.dc.DrawBitmap(
                &self.blurred,
                Some(&dest),
                opacity,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
        }
    }
}
