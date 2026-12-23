//! Screen capture via DXGI Desktop Duplication.
//!
//! Why Desktop Duplication instead of Windows.Graphics.Capture:
//! - no yellow capture border and no consent/border toggling,
//! - no WinRT activation (CoreMessaging, dispatcher queue) => fewer DLLs, less RAM,
//! - delivers a GPU texture on *our* D3D device, so the frozen frame goes to
//!   D2D without a CPU round trip.
//!
//! Limits: one output at a time, does not work on the secure desktop (lock
//! screen, UAC: `E_ACCESSDENIED`), and the output must be on the adapter of our
//! device (fine on Snapdragon: one GPU).

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct2D::Common::D2D1_ALPHA_MODE_IGNORE;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::Interface;

use crate::gfx::Gfx;
use crate::metrics::now_s;

#[derive(Debug, Default, Clone, Copy)]
pub struct CaptureTimings {
    pub find_output_ms: f64,
    pub duplicate_ms: f64,
    pub acquire_ms: f64,
    pub copy_ms: f64,
    pub total_ms: f64,
    pub attempts: u32,
    pub last_present_time: i64,
    pub accumulated_frames: u32,
    pub rotation: i32,
}

pub struct Captured {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub timings: CaptureTimings,
}

impl Captured {
    /// The texture as a D2D bitmap at the monitor DPI, so one texel maps to
    /// one physical pixel.
    pub fn bitmap(&self, gfx: &Gfx, dpi: f32) -> windows::core::Result<ID2D1Bitmap1> {
        gfx.bitmap_from_texture(&self.texture, dpi, D2D1_ALPHA_MODE_IGNORE)
    }
}

#[derive(Debug)]
pub enum CaptureError {
    /// Secure desktop (lock screen, UAC prompt) or another session owns the
    /// screen. The caller should simply show nothing.
    AccessDenied,
    /// The monitor is not attached to our adapter.
    NoOutput,
    Other(windows::core::Error),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::AccessDenied => f.write_str(pilotlight_core::tr!(
                "Bildschirmaufnahme nicht erlaubt (gesicherter Desktop)",
                "Screen capture isn't allowed (secure desktop)"
            )),
            CaptureError::NoOutput => f.write_str(pilotlight_core::tr!(
                "Monitor nicht gefunden",
                "Display not found"
            )),
            CaptureError::Other(e) => f.write_str(&pilotlight_core::tr!(
                "Bildschirmaufnahme fehlgeschlagen: {e}",
                "Screen capture failed: {e}",
                e = e
            )),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<windows::core::Error> for CaptureError {
    fn from(e: windows::core::Error) -> Self {
        if e.code() == E_ACCESSDENIED {
            CaptureError::AccessDenied
        } else {
            CaptureError::Other(e)
        }
    }
}

pub fn capture_monitor(gfx: &Gfx, monitor: HMONITOR) -> Result<Captured, CaptureError> {
    unsafe {
        let mut t = CaptureTimings::default();
        let t0 = now_s();

        let mut index = 0;
        let output = loop {
            let o = gfx
                .adapter
                .EnumOutputs(index)
                .map_err(|_| CaptureError::NoOutput)?;
            if o.GetDesc()?.Monitor == monitor {
                break o;
            }
            index += 1;
        };
        t.rotation = output.GetDesc()?.Rotation.0;
        let t1 = now_s();

        // DuplicateOutput1 lets us ask for BGRA explicitly; on an HDR desktop
        // DXGI then converts instead of handing out FP16.
        let dup = match output.cast::<IDXGIOutput5>() {
            Ok(o5) => o5.DuplicateOutput1(&gfx.d3d, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])?,
            Err(_) => output.cast::<IDXGIOutput1>()?.DuplicateOutput(&gfx.d3d)?,
        };
        let t2 = now_s();

        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // The first AcquireNextFrame after DuplicateOutput normally returns the
        // current desktop image at once. A frame with LastPresentTime == 0 has
        // no image yet (black; seen while a full-screen overlay is up), so it
        // is released and we wait for the next real one.
        let mut last_err = None;
        for attempt in 0..8 {
            t.attempts = attempt + 1;
            match dup.AcquireNextFrame(
                if attempt == 0 { 200 } else { 50 },
                &mut info,
                &mut resource,
            ) {
                Ok(()) if info.LastPresentTime == 0 && attempt < 7 => {
                    resource = None;
                    dup.ReleaseFrame()?;
                }
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) if e.code() == E_ACCESSDENIED => return Err(CaptureError::AccessDenied),
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            return Err(e.into());
        }
        t.last_present_time = info.LastPresentTime;
        t.accumulated_frames = info.AccumulatedFrames;
        let t3 = now_s();

        let src: ID3D11Texture2D = resource.ok_or(CaptureError::NoOutput)?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        // Our own copy: the duplication texture must be released right away,
        // and D2D needs SHADER_RESOURCE to sample from it.
        let own_desc = D3D11_TEXTURE2D_DESC {
            MipLevels: 1,
            ArraySize: 1,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            ..desc
        };
        let mut own = None;
        gfx.d3d.CreateTexture2D(&own_desc, None, Some(&mut own))?;
        let own = own.ok_or(CaptureError::NoOutput)?;
        gfx.d3d_ctx.CopyResource(&own, &src);
        dup.ReleaseFrame()?;
        drop(dup);
        let t4 = now_s();

        t.find_output_ms = (t1 - t0) * 1000.0;
        t.duplicate_ms = (t2 - t1) * 1000.0;
        t.acquire_ms = (t3 - t2) * 1000.0;
        t.copy_ms = (t4 - t3) * 1000.0;
        t.total_ms = (t4 - t0) * 1000.0;
        Ok(Captured {
            texture: own,
            width: desc.Width,
            height: desc.Height,
            timings: t,
        })
    }
}
