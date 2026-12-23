//! Pixels for attachments: WIC decoding (the Circle to Search handoff and
//! the `--screen-image` test input), box-filtered thumbnails and Direct2D
//! bitmaps from memory.

use std::path::Path;

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, ID2D1Bitmap1,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory2, GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICImagingFactory,
    WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::HSTRING;

use pilotlight_ui::gfx::Gfx;

/// Premultiplied BGRA, top-down.
#[derive(Clone)]
pub struct Pixels {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pixels({}x{})", self.width, self.height)
    }
}

/// COM for the current thread, for WIC. Background threads only: the UI
/// thread keeps whatever apartment it has.
struct Com(bool);

impl Com {
    fn init() -> Com {
        // SAFETY: plain call; balanced in Drop when it succeeded.
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}

fn factory() -> Result<IWICImagingFactory, String> {
    // SAFETY: COM is initialised by the caller (`Com`).
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| e.message())
}

fn decode(factory: &IWICImagingFactory, decoder: &IWICBitmapDecoder) -> Result<Pixels, String> {
    // SAFETY: WIC objects used on the thread that created them.
    unsafe {
        let frame = decoder.GetFrame(0).map_err(|e| e.message())?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &frame)
            .map_err(|e| e.message())?;
        let (mut w, mut h) = (0u32, 0u32);
        source.GetSize(&mut w, &mut h).map_err(|e| e.message())?;
        if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
            return Err(pilotlight_core::tr!(
                "ungültige Bildgröße {w}×{h}",
                "invalid image size {w}×{h}",
                w = w,
                h = h
            ));
        }
        let stride = w * 4;
        let mut data = vec![0u8; stride as usize * h as usize];
        source
            .CopyPixels(std::ptr::null(), stride, &mut data)
            .map_err(|e| e.message())?;
        let _ = factory;
        Ok(Pixels {
            data,
            width: w,
            height: h,
            stride,
        })
    }
}

pub fn decode_file(path: &Path) -> Result<Pixels, String> {
    let _com = Com::init();
    let f = factory()?;
    // SAFETY: valid path string for the call.
    let decoder = unsafe {
        f.CreateDecoderFromFilename(
            &HSTRING::from(path.as_os_str()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }
    .map_err(|e| format!("{}: {}", path.display(), e.message()))?;
    decode(&f, &decoder)
}

pub fn decode_bytes(bytes: &[u8]) -> Result<Pixels, String> {
    let _com = Com::init();
    let f = factory()?;
    // SAFETY: the stream reads from `bytes`, which outlives every WIC object here.
    unsafe {
        let stream = f.CreateStream().map_err(|e| e.message())?;
        stream
            .InitializeFromMemory(bytes)
            .map_err(|e| e.message())?;
        let decoder = f
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|e| e.message())?;
        decode(&f, &decoder)
    }
}

/// Shrinks `p` to fit `max_w` x `max_h` with a box filter (never enlarges).
/// `opaque` forces alpha to 255: screen captures carry no meaningful alpha.
pub fn thumbnail(p: &Pixels, max_w: u32, max_h: u32, opaque: bool) -> Pixels {
    let s = (max_w as f64 / p.width as f64)
        .min(max_h as f64 / p.height as f64)
        .min(1.0);
    let w = ((p.width as f64 * s).round() as u32).max(1);
    let h = ((p.height as f64 * s).round() as u32).max(1);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for ty in 0..h {
        let y0 = (ty as u64 * p.height as u64 / h as u64) as u32;
        let y1 = (((ty + 1) as u64 * p.height as u64 / h as u64) as u32).max(y0 + 1);
        for tx in 0..w {
            let x0 = (tx as u64 * p.width as u64 / w as u64) as u32;
            let x1 = (((tx + 1) as u64 * p.width as u64 / w as u64) as u32).max(x0 + 1);
            let mut acc = [0u32; 4];
            // Every second source pixel is plenty for a thumbnail and halves
            // the work on a 5 MP capture.
            let step = if (x1 - x0) * (y1 - y0) > 16 { 2 } else { 1 };
            let mut n = 0u32;
            for y in (y0..y1.min(p.height)).step_by(step) {
                let row = (y * p.stride) as usize;
                for x in (x0..x1.min(p.width)).step_by(step) {
                    let i = row + x as usize * 4;
                    for (a, v) in acc.iter_mut().zip(&p.data[i..i + 4]) {
                        *a += *v as u32;
                    }
                    n += 1;
                }
            }
            let o = ((ty * w + tx) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n.max(1)) as u8;
            }
            if opaque {
                out[o + 3] = 255;
            }
        }
    }
    Pixels {
        data: out,
        width: w,
        height: h,
        stride: w * 4,
    }
}

/// Uploads small pixels (thumbnails) as a Direct2D bitmap.
pub fn to_bitmap(gfx: &Gfx, p: &Pixels) -> windows::core::Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    // SAFETY: `p.data` holds `height` rows of `stride` bytes.
    unsafe {
        gfx.dc.CreateBitmap(
            D2D_SIZE_U {
                width: p.width,
                height: p.height,
            },
            Some(p.data.as_ptr() as *const _),
            p.stride,
            &props,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Pixels {
        Pixels {
            data: bgra.repeat((w * h) as usize),
            width: w,
            height: h,
            stride: w * 4,
        }
    }

    #[test]
    fn thumbnails_keep_aspect_and_colour() {
        let p = solid(2880, 1800, [10, 20, 30, 0]);
        let t = thumbnail(&p, 192, 120, true);
        assert_eq!((t.width, t.height), (192, 120));
        assert_eq!(&t.data[..4], &[10, 20, 30, 255]);
        let small = solid(40, 10, [1, 2, 3, 4]);
        let t = thumbnail(&small, 192, 120, false);
        assert_eq!((t.width, t.height), (40, 10), "never enlarges");
        assert_eq!(&t.data[..4], &[1, 2, 3, 4]);
    }

    #[test]
    fn png_bytes_decode() {
        let path =
            std::env::temp_dir().join(format!("pilotlight-assist-{}.png", std::process::id()));
        let w = 3u32;
        let mut bgra = Vec::new();
        for i in 0..(w * 2) {
            bgra.extend_from_slice(&[i as u8 * 10, 0, 200, 255]);
        }
        pilotlight_ui::gfx::write_png(path.to_str().unwrap(), w, 2, w * 4, &bgra).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let p = decode_bytes(&bytes).unwrap();
        assert_eq!((p.width, p.height), (3, 2));
        assert_eq!(&p.data[4..8], &[10, 0, 200, 255]);
        assert!(decode_bytes(b"not a png").is_err());
    }
}
