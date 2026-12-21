//! A window's composition swap chain hosted in a DirectComposition visual.
//!
//! Why a composition swap chain and not a classic HWND swap chain:
//! - premultiplied alpha (needed for the pill over the acrylic backdrop and for
//!   fading the overlay out to the live desktop),
//! - no GDI redirection surface (WS_EX_NOREDIRECTIONBITMAP) = one full-screen
//!   surface less, ~20 MB at 2880x1800,
//! - the visual gets opacity/transform from DWM for free (fade + scale without
//!   re-rendering).

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, Result};
use windows_numerics::Matrix4x4;

use super::gfx::Gfx;

pub struct WindowSurface {
    pub swap: IDXGISwapChain2,
    pub waitable: HANDLE,
    pub target: ID2D1Bitmap1,
    _dcomp_target: IDCompositionTarget,
    pub visual: IDCompositionVisual3,
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
}

impl WindowSurface {
    /// `topmost`: whether our visual sits above the window's redirection
    /// surface (matters only for windows that still have one).
    pub fn new(gfx: &Gfx, hwnd: HWND, width: u32, height: u32, dpi: f32, topmost: bool) -> Result<Self> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                // Two buffers is the minimum for flip model; each full-screen
                // buffer costs ~20 MB at 2880x1800, so no triple buffering.
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
            };
            let swap1 = gfx.dxgi_factory.CreateSwapChainForComposition(&gfx.d3d, &desc, None)?;
            let swap: IDXGISwapChain2 = swap1.cast()?;
            // Latency 1 + waiting on the waitable before drawing = we always
            // render with the freshest timestamp and never queue stale frames.
            swap.SetMaximumFrameLatency(1)?;
            let waitable = swap.GetFrameLatencyWaitableObject();

            let surface: IDXGISurface = swap.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let target = gfx.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;

            let dcomp_target = gfx.dcomp.CreateTargetForHwnd(hwnd, topmost)?;
            let visual2 = gfx.dcomp.CreateVisual()?;
            visual2.SetContent(&swap)?;
            dcomp_target.SetRoot(&visual2)?;
            let visual: IDCompositionVisual3 = visual2.cast()?;

            Ok(Self { swap, waitable, target, _dcomp_target: dcomp_target, visual, width, height, dpi })
        }
    }

    pub fn bind(&self, gfx: &Gfx) {
        unsafe {
            gfx.dc.SetTarget(&self.target);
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

    pub fn set_scale_around(&self, s: f32, cx: f32, cy: f32) -> Result<()> {
        let m = Matrix4x4 {
            m11: s, m12: 0.0, m13: 0.0, m14: 0.0,
            m21: 0.0, m22: s, m23: 0.0, m24: 0.0,
            m31: 0.0, m32: 0.0, m33: 1.0, m34: 0.0,
            m41: cx - s * cx, m42: cy - s * cy, m43: 0.0, m44: 1.0,
        };
        unsafe { self.visual.SetTransform2(&m) }
    }
}
