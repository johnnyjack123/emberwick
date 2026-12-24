//! Image files and encoded bytes to pixels, with WIC (every format Windows can
//! decode). The apps have their own copy next to their Direct2D code; this one
//! keeps the runtime free of UI dependencies.

use std::path::Path;

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory2, GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICImagingFactory,
    WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::HSTRING;

/// Largest side WIC output may have; OCR checks the total pixel count itself.
const MAX_SIDE: u32 = 16_384;

/// Premultiplied BGRA, top-down, stride `width * 4`.
pub struct Pixels {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// COM for the calling (request) thread.
struct Com(bool);

impl Com {
    fn init() -> Com {
        // Leaving must not tear the apartment down under another thread.
        emberwick_core::com::keep_mta();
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

fn decode(decoder: &IWICBitmapDecoder) -> Result<Pixels, String> {
    // SAFETY: WIC objects used on the thread that created them.
    unsafe {
        let frame = decoder.GetFrame(0).map_err(|e| e.message())?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &frame)
            .map_err(|e| e.message())?;
        let (mut w, mut h) = (0u32, 0u32);
        source.GetSize(&mut w, &mut h).map_err(|e| e.message())?;
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
            return Err(emberwick_core::tr!(
                "ungültige Bildgröße {w}×{h}",
                "invalid image size {w}×{h}",
                w = w,
                h = h
            ));
        }
        let mut data = vec![0u8; w as usize * 4 * h as usize];
        source
            .CopyPixels(std::ptr::null(), w * 4, &mut data)
            .map_err(|e| e.message())?;
        Ok(Pixels {
            data,
            width: w,
            height: h,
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
    .map_err(|e| e.message())?;
    decode(&decoder)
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
        decode(&decoder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2×1 PNG: one opaque red pixel, one fully transparent.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0xf4,
        0x22, 0x7f, 0x8a, 0x00, 0x00, 0x00, 0x0f, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x44, 0x0c, 0x0c, 0x00, 0x0c, 0xfc, 0x01, 0xff, 0xe5, 0x86, 0xa8, 0xd2,
        0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn png_bytes_decode_to_premultiplied_bgra() {
        let p = decode_bytes(PNG).unwrap();
        assert_eq!((p.width, p.height), (2, 1));
        assert_eq!(&p.data[..4], &[0, 0, 255, 255], "red, opaque");
        assert_eq!(p.data[7], 0, "second pixel transparent");
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(decode_bytes(b"kein Bild").is_err());
        assert!(decode_file(Path::new(r"C:\gibt\es\nicht.png")).is_err());
    }
}
