//! A window's composition swap chain hosted in a DirectComposition visual.
//!
//! Why a composition swap chain and not a classic HWND swap chain:
//! - premultiplied alpha (needed for content over the acrylic backdrop and for
//!   fading the overlay out to the live desktop),
//! - no GDI redirection surface (WS_EX_NOREDIRECTIONBITMAP) = one full-screen
//!   surface less, ~20 MB at 2880x1800,
//! - the visual gets opacity/transform from DWM for free (fade + scale without
//!   re-rendering).

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, Result};
use windows_numerics::Matrix4x4;

use crate::gfx::Gfx;

const SWAP_FLAGS: DXGI_SWAP_CHAIN_FLAG = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;

/// Buffer sizes are rounded up to this many pixels. On the Snapdragon X
/// Elite (Adreno driver), a composition swap chain of about 1 MP with an odd
/// height made the first text draw reserve ~64 MB of private memory and
/// stall for 300-400 ms; aligned sizes avoid both. Content is drawn from the
/// top-left corner and the window clips the spare pixels.
const ALIGN: u32 = 16;

fn align(v: u32) -> u32 {
    v.max(1).div_ceil(ALIGN) * ALIGN
}

pub struct WindowSurface {
    pub swap: IDXGISwapChain2,
    pub waitable: HANDLE,
    target: Option<ID2D1Bitmap1>,
    _dcomp_target: IDCompositionTarget,
    pub visual: IDCompositionVisual3,
    /// Physical pixels.
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
}

impl WindowSurface {
    /// `topmost`: whether our visual sits above the window's redirection
    /// surface (matters only for windows that still have one).
    pub fn new(
        gfx: &Gfx,
        hwnd: HWND,
        width: u32,
        height: u32,
        dpi: f32,
        topmost: bool,
    ) -> Result<Self> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: align(width),
                Height: align(height),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                // Two buffers is the minimum for flip model; each full-screen
                // buffer costs ~20 MB at 2880x1800, so no triple buffering.
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: SWAP_FLAGS.0 as u32,
            };
            let swap1 = gfx
                .dxgi_factory
                .CreateSwapChainForComposition(&gfx.d3d, &desc, None)?;
            let swap: IDXGISwapChain2 = swap1.cast()?;
            // Latency 1 + waiting on the waitable before drawing = we always
            // render with the freshest timestamp and never queue stale frames.
            swap.SetMaximumFrameLatency(1)?;
            let waitable = swap.GetFrameLatencyWaitableObject();

            let dcomp_target = gfx.dcomp.CreateTargetForHwnd(hwnd, topmost)?;
            let visual2 = gfx.dcomp.CreateVisual()?;
            visual2.SetContent(&swap)?;
            dcomp_target.SetRoot(&visual2)?;
            let visual: IDCompositionVisual3 = visual2.cast()?;

            let mut s = Self {
                swap,
                waitable,
                target: None,
                _dcomp_target: dcomp_target,
                visual,
                width: desc.Width,
                height: desc.Height,
                dpi,
            };
            s.target = Some(s.create_target(gfx)?);
            Ok(s)
        }
    }

    fn create_target(&self, gfx: &Gfx) -> Result<ID2D1Bitmap1> {
        unsafe {
            let surface: IDXGISurface = self.swap.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            gfx.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))
        }
    }

    /// Resizes the buffers (physical pixels). The D2D target must be released
    /// first: ResizeBuffers fails while any reference to a buffer is alive.
    pub fn resize(&mut self, gfx: &Gfx, width: u32, height: u32, dpi: f32) -> Result<()> {
        let (width, height) = (align(width), align(height));
        if width == self.width && height == self.height && dpi == self.dpi {
            return Ok(());
        }
        unsafe {
            gfx.dc.SetTarget(None::<&ID2D1Image>);
            self.target = None;
            self.swap
                .ResizeBuffers(0, width, height, DXGI_FORMAT_UNKNOWN, SWAP_FLAGS)?;
        }
        self.width = width;
        self.height = height;
        self.dpi = dpi;
        self.target = Some(self.create_target(gfx)?);
        Ok(())
    }

    /// Buffer size in DIPs (may exceed the window: buffers are aligned).
    pub fn size_dip(&self) -> (f32, f32) {
        let s = self.dpi / 96.0;
        (self.width as f32 / s, self.height as f32 / s)
    }

    pub fn bind(&self, gfx: &Gfx) {
        unsafe {
            match &self.target {
                Some(t) => gfx.dc.SetTarget(t),
                None => gfx.dc.SetTarget(None::<&ID2D1Image>),
            }
            gfx.dc.SetDpi(self.dpi, self.dpi);
        }
    }

    pub fn present(&self) -> Result<()> {
        unsafe { self.swap.Present(1, DXGI_PRESENT(0)).ok() }
    }

    /// Opacity and transform are applied by DWM at composition time, so fades
    /// and scale animations cost no extra rendering in our process.
    pub fn set_opacity(&self, o: f32) -> Result<()> {
        unsafe { self.visual.SetOpacity2(o.clamp(0.0, 1.0)) }
    }

    /// Scale around a point given in physical pixels, plus a translation.
    pub fn set_transform(&self, scale: f32, cx: f32, cy: f32, dx: f32, dy: f32) -> Result<()> {
        let s = scale;
        #[rustfmt::skip]
        let m = Matrix4x4 {
            m11: s, m12: 0.0, m13: 0.0, m14: 0.0,
            m21: 0.0, m22: s, m23: 0.0, m24: 0.0,
            m31: 0.0, m32: 0.0, m33: 1.0, m34: 0.0,
            m41: cx - s * cx + dx, m42: cy - s * cy + dy, m43: 0.0, m44: 1.0,
        };
        unsafe { self.visual.SetTransform2(&m) }
    }

    pub fn set_scale_around(&self, s: f32, cx: f32, cy: f32) -> Result<()> {
        self.set_transform(s, cx, cy, 0.0, 0.0)
    }
}
