//! The frozen screen: what the overlay shows, and what OCR, Lens and the
//! assistant get their pixels from.

use std::path::Path;
use std::sync::Arc;

use emberwick_ui::capture::{self, CaptureError, Captured};
use emberwick_ui::gfx::Gfx;
use emberwick_ui::window::MonitorInfo;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, ID2D1Bitmap1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::{HSTRING, Result};

/// CPU copy of the shot, shared with the OCR thread without copying.
#[derive(Clone)]
pub struct Pixels {
    pub data: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

/// Pixel rectangle inside the shot (left/top inclusive, right/bottom exclusive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PxRect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl PxRect {
    /// Rounds and clamps a rectangle in pixel coordinates (any corner
    /// order) to a `w` x `h` image; `None` when nothing of it is left.
    pub fn clamped(l: f32, t: f32, r: f32, b: f32, w: u32, h: u32) -> Option<PxRect> {
        let cl = |v: f32, max: u32| v.round().clamp(0.0, max as f32) as u32;
        let (l, r) = (cl(l.min(r), w), cl(l.max(r), w));
        let (t, b) = (cl(t.min(b), h), cl(t.max(b), h));
        (r > l && b > t).then_some(PxRect {
            left: l,
            top: t,
            right: r,
            bottom: b,
        })
    }

    pub fn width(&self) -> u32 {
        self.right - self.left
    }

    pub fn height(&self) -> u32 {
        self.bottom - self.top
    }
}

impl Pixels {
    /// The crop as a slice starting at its top-left pixel; rows keep the
    /// full image stride (what `emberwick_net::image::encode_bgra` expects).
    pub fn crop_slice(&self, r: PxRect) -> &[u8] {
        let start = r.top as usize * self.stride as usize + r.left as usize * 4;
        let end = (r.bottom as usize - 1) * self.stride as usize + r.right as usize * 4;
        &self.data[start..end]
    }

    /// Tightly packed copy of a crop (stride = width * 4).
    pub fn crop_tight(&self, r: PxRect) -> Vec<u8> {
        let row = r.width() as usize * 4;
        let mut out = Vec::with_capacity(row * r.height() as usize);
        for y in r.top..r.bottom {
            let s = y as usize * self.stride as usize + r.left as usize * 4;
            out.extend_from_slice(&self.data[s..s + row]);
        }
        out
    }
}

pub struct Shot {
    pub bitmap: ID2D1Bitmap1,
    pub width: u32,
    pub height: u32,
    /// Physical pixels of the shot per DIP of the overlay window.
    pub px_per_dip: f32,
    pixels: Option<Pixels>,
    readback: Option<Readback>,
    /// Kept alive while the bitmap wraps it.
    _texture: Option<ID3D11Texture2D>,
}

impl Shot {
    /// Desktop Duplication of the monitor; the CPU copy follows later with
    /// [`Shot::start_readback`] so it does not delay the first frame.
    pub fn capture(
        gfx: &Gfx,
        mon: &MonitorInfo,
    ) -> std::result::Result<(Shot, capture::CaptureTimings), CaptureError> {
        let Captured {
            texture,
            width,
            height,
            timings,
        } = capture::capture_monitor(gfx, mon.handle)?;
        let bitmap = gfx.bitmap_from_texture(&texture, mon.dpi as f32, D2D1_ALPHA_MODE_IGNORE)?;
        Ok((
            Shot {
                bitmap,
                width,
                height,
                px_per_dip: mon.scale(),
                pixels: None,
                readback: None,
                _texture: Some(texture),
            },
            timings,
        ))
    }

    /// A PNG instead of the screen (`--image`, tests, snapshots), stretched
    /// over a window of `win_w` DIPs width.
    pub fn from_png(gfx: &Gfx, path: &Path, win_w: f32) -> Result<Shot> {
        let px = decode_png(path)?;
        Self::from_pixels(gfx, px, win_w)
    }

    pub fn from_pixels(gfx: &Gfx, px: Pixels, win_w: f32) -> Result<Shot> {
        let px_per_dip = px.width as f32 / win_w;
        let bitmap = unsafe {
            gfx.dc.CreateBitmap(
                D2D_SIZE_U {
                    width: px.width,
                    height: px.height,
                },
                Some(px.data.as_ptr() as *const _),
                px.stride,
                &D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.0 * px_per_dip,
                    dpiY: 96.0 * px_per_dip,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    ..Default::default()
                },
            )?
        };
        Ok(Shot {
            bitmap,
            width: px.width,
            height: px.height,
            px_per_dip,
            pixels: Some(px),
            readback: None,
            _texture: None,
        })
    }

    pub fn pixels(&self) -> Option<&Pixels> {
        self.pixels.as_ref()
    }

    /// Queues the GPU-to-CPU copy of a captured shot.
    pub fn start_readback(&mut self, gfx: &Gfx) -> Result<()> {
        if self.pixels.is_some() || self.readback.is_some() {
            return Ok(());
        }
        if let Some(tex) = &self._texture {
            self.readback = Some(Readback::start(gfx, tex, self.width, self.height)?);
        }
        Ok(())
    }

    /// Finishes the readback once the GPU is done, without waiting for it.
    /// Returns the pixels the first time they become available.
    pub fn poll_readback(&mut self, gfx: &Gfx) -> Result<Option<Pixels>> {
        let Some(rb) = &self.readback else {
            return Ok(None);
        };
        match rb.try_read(gfx, self.width, self.height)? {
            Some(px) => {
                self.readback = None;
                self.pixels = Some(px.clone());
                Ok(Some(px))
            }
            None => Ok(None),
        }
    }

    pub fn readback_pending(&self) -> bool {
        self.readback.is_some()
    }

    /// The CPU copy, waiting for the readback if needed (after the window
    /// is gone, when an action needs the pixels).
    pub fn ensure_pixels(&mut self, gfx: &Gfx) -> Result<&Pixels> {
        if self.pixels.is_none() {
            self.start_readback(gfx)?;
            let t0 = std::time::Instant::now();
            while self.poll_readback(gfx)?.is_none() {
                if t0.elapsed() > std::time::Duration::from_secs(2) || self.readback.is_none() {
                    return Err(windows::core::Error::from_hresult(
                        windows::Win32::Foundation::E_FAIL,
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        Ok(self.pixels.as_ref().expect("pixels after readback"))
    }
}

struct Readback {
    staging: ID3D11Texture2D,
}

impl Readback {
    fn start(gfx: &Gfx, tex: &ID3D11Texture2D, w: u32, h: u32) -> Result<Self> {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            gfx.d3d.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.expect("CreateTexture2D returned no texture");
            gfx.d3d_ctx.CopyResource(&staging, tex);
            gfx.d3d_ctx.Flush();
            Ok(Self { staging })
        }
    }

    fn try_read(&self, gfx: &Gfx, w: u32, h: u32) -> Result<Option<Pixels>> {
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // DO_NOT_WAIT: a frame of the opening animation must never stall
            // on the copy; the next update simply tries again.
            match gfx.d3d_ctx.Map(
                &self.staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            ) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
                Err(e) => return Err(e),
            }
            let pitch = mapped.RowPitch;
            let len = pitch as usize * (h as usize - 1) + w as usize * 4;
            let data = std::slice::from_raw_parts(mapped.pData as *const u8, len).to_vec();
            gfx.d3d_ctx.Unmap(&self.staging, 0);
            Ok(Some(Pixels {
                data: Arc::new(data),
                width: w,
                height: h,
                stride: pitch,
            }))
        }
    }
}

/// Decodes an image file to BGRA with WIC.
pub fn decode_png(path: &Path) -> Result<Pixels> {
    // WIC opens the file itself; it gets only a path this process may read.
    emberwick_core::files::check(emberwick_core::files::Op::Read, path).map_err(|e| {
        windows::core::Error::new(windows::Win32::Foundation::E_ACCESSDENIED, e.to_string())
    })?;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = wic.CreateDecoderFromFilename(
            &HSTRING::from(path.as_os_str()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h)?;
        let stride = w * 4;
        let mut data = vec![0u8; (stride * h) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut data)?;
        Ok(Pixels {
            data: Arc::new(data),
            width: w,
            height: h,
            stride,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(w: u32, h: u32, stride: u32) -> Pixels {
        let mut data = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = (y * stride + x * 4) as usize;
                data[i] = x as u8;
                data[i + 1] = y as u8;
            }
        }
        Pixels {
            data: Arc::new(data),
            width: w,
            height: h,
            stride,
        }
    }

    #[test]
    fn crops_respect_stride_and_bounds() {
        let p = pixels(10, 8, 48);
        assert_eq!(PxRect::clamped(-5.0, -5.0, 0.2, 3.0, 10, 8), None);
        let r = PxRect::clamped(12.0, 9.0, 7.6, 2.2, 10, 8).unwrap();
        assert_eq!(
            r,
            PxRect {
                left: 8,
                top: 2,
                right: 10,
                bottom: 8
            }
        );
        let tight = p.crop_tight(r);
        assert_eq!(tight.len(), 2 * 6 * 4);
        assert_eq!((tight[0], tight[1]), (8, 2));
        assert_eq!((tight[4], tight[5]), (9, 2));
        assert_eq!((tight[8], tight[9]), (8, 3));
        let s = p.crop_slice(r);
        assert_eq!((s[0], s[1]), (8, 2));
        assert_eq!((s[48], s[49]), (8, 3));
        assert_eq!(s.len(), 5 * 48 + 8);
    }
}
