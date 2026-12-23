//! Downscaling and JPEG encoding through WIC (Windows Imaging Component).
//!
//! WIC ships with Windows, so decoding, high-quality scaling and JPEG/PNG
//! encoding add no code to the binary. The real app already depends on
//! windows-rs for Direct2D, which uses WIC itself.

use std::path::Path;

use windows::Win32::Foundation::{
    E_INVALIDARG, GENERIC_READ, WINCODEC_ERR_INSUFFICIENTBUFFER, WINCODEC_ERR_PALETTEUNAVAILABLE,
};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STREAM_SEEK_END,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_R4, VT_UI1,
};
use windows::core::{GUID, HSTRING, Interface, PWSTR, w};

use crate::error::Result;
use crate::win::ComGuard;

/// Size and quality limits for an outgoing image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageLimits {
    pub max_long_edge: u32,
    pub max_pixels: u64,
    /// WIC `ImageQuality`, 0.0..=1.0.
    pub jpeg_quality: f32,
    /// 4:4:4 chroma keeps thin coloured text (links, syntax highlighting)
    /// sharp. 4:2:0 was 25-35 % smaller on the synthetic test frame and is
    /// fine for photos.
    pub chroma_444: bool,
}

impl ImageLimits {
    /// For vision LLMs.
    ///
    /// Target screens here are ~2880x1800 at 150-200 % scaling, i.e. about
    /// 1440-1920 logical pixels wide. Scaling down to 1920 keeps UI text at
    /// roughly its designed 1x size, which vision models read reliably;
    /// going lower starts to lose small print. 2.3 MP caps tall crops. At
    /// DeepSeek V4.1 Flash prices (~$0.13 per million prompt tokens) even a
    /// full-screen image costs a fraction of a cent, so readability wins
    /// over token thrift.
    pub const LLM: ImageLimits = ImageLimits {
        max_long_edge: 1920,
        max_pixels: 1920 * 1200,
        jpeg_quality: 0.85,
        chroma_444: true,
    };

    /// For Google Lens. Lens downsizes internally; 1600 px keeps enough
    /// detail for text and product matching while the base64 page stays
    /// small.
    pub const LENS: ImageLimits = ImageLimits {
        max_long_edge: 1600,
        max_pixels: 1600 * 1600,
        jpeg_quality: 0.90,
        chroma_444: false,
    };
}

#[derive(Debug, Clone)]
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
    pub src_width: u32,
    pub src_height: u32,
}

impl EncodedImage {
    pub fn data_url(&self) -> String {
        let mut s = format!("data:{};base64,", self.mime);
        crate::b64::encode_into(&self.bytes, &mut s);
        s
    }
}

/// Target size that respects both limits, preserving aspect ratio and
/// never upscaling.
pub fn fit(w: u32, h: u32, lim: &ImageLimits) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w, h);
    }
    let by_edge = lim.max_long_edge as f64 / w.max(h) as f64;
    let by_area = (lim.max_pixels as f64 / (w as f64 * h as f64)).sqrt();
    let s = by_edge.min(by_area).min(1.0);
    if s >= 1.0 {
        return (w, h);
    }
    // Floor (with a small epsilon for exact ratios like 2880 -> 1920) so the
    // result never exceeds a limit through rounding.
    let dim = |v: u32| (((v as f64 * s) + 1e-6).floor() as u32).max(1);
    (dim(w), dim(h))
}

fn factory() -> Result<IWICImagingFactory> {
    Ok(unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER)? })
}

/// Encodes an image file (any format WIC can read) for an LLM or Lens.
pub fn encode_file(path: &Path, lim: &ImageLimits) -> Result<EncodedImage> {
    // WIC opens the file itself; it gets only a path this process may read.
    emberwick_core::files::check(emberwick_core::files::Op::Read, path)?;
    let _com = ComGuard::init()?;
    let f = factory()?;
    let decoder = unsafe {
        f.CreateDecoderFromFilename(
            &HSTRING::from(path.as_os_str()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?
    };
    let frame: IWICBitmapSource = unsafe { decoder.GetFrame(0)?.cast()? };
    let source = if has_alpha(&f, &frame)? {
        flatten_on_white(&f, &frame)?
    } else {
        frame
    };
    encode_source(&f, &source, lim)
}

/// Encodes a screen capture or a crop of one, reading straight from the
/// capture buffer. For a crop, pass the slice starting at its top-left pixel
/// and the full frame's stride. Alpha is ignored on purpose: desktop capture
/// APIs do not guarantee meaningful alpha values.
pub fn encode_bgra(
    pixels: &[u8],
    w: u32,
    h: u32,
    stride: u32,
    lim: &ImageLimits,
) -> Result<EncodedImage> {
    let needed = stride as usize * h.saturating_sub(1) as usize + w as usize * 4;
    if stride < w * 4 || pixels.len() < needed {
        return Err(crate::Error::InvalidImage(emberwick_core::tr!(
            "Puffer zu klein für {w}×{h} bei Zeilenabstand {stride}",
            "buffer too small for {w}×{h} with a row pitch of {stride}",
            w = w,
            h = h,
            stride = stride
        )));
    }
    let _com = ComGuard::init()?;
    let f = factory()?;
    // CreateBitmapFromMemory would copy the whole frame (20 MB for
    // 2880x1800). The borrowed source lets the scaler read rows straight
    // from the capture buffer instead.
    let src: IWICBitmapSource = FrameSource {
        ptr: pixels.as_ptr(),
        w,
        h,
        stride,
    }
    .into();
    let out = encode_source(&f, &src, lim);
    // The pipeline objects are gone once encode_source returns; this must
    // be the last reference so nothing can read `pixels` after we return.
    drop(src);
    out
}

/// IWICBitmapSource over a borrowed BGRA buffer.
///
/// Holds a raw pointer, so it is only created inside `encode_bgra`, which
/// keeps the buffer borrowed until every WIC object using it is released.
#[windows::core::implement(IWICBitmapSource)]
struct FrameSource {
    ptr: *const u8,
    w: u32,
    h: u32,
    stride: u32,
}

// SAFETY: the pointer is only ever read, the buffer is borrowed immutably
// for the object's whole life (see `encode_bgra`), and WIC may call from any
// thread because its objects are free-threaded.
unsafe impl Send for FrameSource {}
unsafe impl Sync for FrameSource {}

impl IWICBitmapSource_Impl for FrameSource_Impl {
    fn GetSize(&self, pw: *mut u32, ph: *mut u32) -> windows::core::Result<()> {
        unsafe {
            *pw = self.w;
            *ph = self.h;
        }
        Ok(())
    }

    fn GetPixelFormat(&self) -> windows::core::Result<GUID> {
        Ok(GUID_WICPixelFormat32bppBGR)
    }

    fn GetResolution(&self, x: *mut f64, y: *mut f64) -> windows::core::Result<()> {
        unsafe {
            *x = 96.0;
            *y = 96.0;
        }
        Ok(())
    }

    fn CopyPalette(&self, _p: windows::core::Ref<IWICPalette>) -> windows::core::Result<()> {
        Err(WINCODEC_ERR_PALETTEUNAVAILABLE.into())
    }

    fn CopyPixels(
        &self,
        prc: *const WICRect,
        cbstride: u32,
        cbbuffersize: u32,
        pbbuffer: *mut u8,
    ) -> windows::core::Result<()> {
        let full = WICRect {
            X: 0,
            Y: 0,
            Width: self.w as i32,
            Height: self.h as i32,
        };
        let rc = if prc.is_null() { full } else { unsafe { *prc } };
        let fits = rc.X >= 0
            && rc.Y >= 0
            && rc.Width >= 0
            && rc.Height >= 0
            && (rc.X + rc.Width) as u32 <= self.w
            && (rc.Y + rc.Height) as u32 <= self.h;
        if !fits || pbbuffer.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let row = rc.Width as usize * 4;
        if rc.Height == 0 || row == 0 {
            return Ok(());
        }
        let need = cbstride as usize * (rc.Height as usize - 1) + row;
        if (cbstride as usize) < row || (cbbuffersize as usize) < need {
            return Err(WINCODEC_ERR_INSUFFICIENTBUFFER.into());
        }
        for y in 0..rc.Height as usize {
            unsafe {
                let src = self
                    .ptr
                    .add((rc.Y as usize + y) * self.stride as usize + rc.X as usize * 4);
                std::ptr::copy_nonoverlapping(src, pbbuffer.add(y * cbstride as usize), row);
            }
        }
        Ok(())
    }
}

fn has_alpha(f: &IWICImagingFactory, src: &IWICBitmapSource) -> Result<bool> {
    let fmt = unsafe { src.GetPixelFormat()? };
    let info: IWICPixelFormatInfo2 = unsafe { f.CreateComponentInfo(&fmt)?.cast()? };
    Ok(unsafe { info.SupportsTransparency()?.as_bool() })
}

/// JPEG has no alpha, and WIC's converter simply drops it. Transparent
/// pixels then show their (often black) colour, which hides dark text on
/// transparent PNGs. Compositing onto white matches what users see in most
/// viewers.
fn flatten_on_white(f: &IWICImagingFactory, src: &IWICBitmapSource) -> Result<IWICBitmapSource> {
    let conv = unsafe { f.CreateFormatConverter()? };
    unsafe {
        conv.Initialize(
            src,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
    }
    let (mut w, mut h) = (0, 0);
    unsafe { conv.GetSize(&mut w, &mut h)? };
    let stride = w * 4;
    let mut buf = vec![0u8; stride as usize * h as usize];
    unsafe { conv.CopyPixels(std::ptr::null(), stride, &mut buf)? };
    for px in buf.as_chunks_mut::<4>().0 {
        // Premultiplied: out = c + (1 - a) * white.
        let inv = 255 - px[3];
        px[0] = px[0].saturating_add(inv);
        px[1] = px[1].saturating_add(inv);
        px[2] = px[2].saturating_add(inv);
        px[3] = 255;
    }
    let bmp =
        unsafe { f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGR, stride, &buf)? };
    Ok(bmp.cast()?)
}

fn encode_source(
    f: &IWICImagingFactory,
    src: &IWICBitmapSource,
    lim: &ImageLimits,
) -> Result<EncodedImage> {
    let (mut w, mut h) = (0, 0);
    unsafe { src.GetSize(&mut w, &mut h)? };
    let (tw, th) = fit(w, h, lim);
    let scaled: IWICBitmapSource = if (tw, th) != (w, h) {
        let s = unsafe { f.CreateBitmapScaler()? };
        // HighQualityCubic averages over the source footprint when
        // shrinking, so thin text strokes fade instead of breaking apart.
        unsafe { s.Initialize(src, tw, th, WICBitmapInterpolationModeHighQualityCubic)? };
        s.cast()?
    } else {
        src.clone()
    };
    let conv = unsafe { f.CreateFormatConverter()? };
    unsafe {
        conv.Initialize(
            &scaled,
            &GUID_WICPixelFormat24bppBGR,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
    }
    let subsampling = if lim.chroma_444 {
        WICJpegYCrCbSubsampling444.0 as u8
    } else {
        WICJpegYCrCbSubsampling420.0 as u8
    };
    let opts = [
        (
            w!("ImageQuality"),
            variant_f32(lim.jpeg_quality.clamp(0.0, 1.0)),
        ),
        (w!("JpegYCrCbSubsampling"), variant_u8(subsampling)),
    ];
    let bytes = write_container(
        f,
        &conv.cast()?,
        &GUID_ContainerFormatJpeg,
        GUID_WICPixelFormat24bppBGR,
        &opts,
    )?;
    Ok(EncodedImage {
        bytes,
        mime: "image/jpeg",
        width: tw,
        height: th,
        src_width: w,
        src_height: h,
    })
}

fn variant_f32(v: f32) -> VARIANT {
    variant(VT_R4, VARIANT_0_0_0 { fltVal: v })
}

fn variant_u8(v: u8) -> VARIANT {
    variant(VT_UI1, VARIANT_0_0_0 { bVal: v })
}

fn variant(vt: VARENUM, value: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: value,
            }),
        },
    }
}

fn write_container(
    f: &IWICImagingFactory,
    src: &IWICBitmapSource,
    container: &GUID,
    mut pixel_format: GUID,
    options: &[(windows::core::PCWSTR, VARIANT)],
) -> Result<Vec<u8>> {
    let (mut w, mut h) = (0, 0);
    unsafe { src.GetSize(&mut w, &mut h)? };
    let stream: IStream = unsafe { CreateStreamOnHGlobal(Default::default(), true)? };
    let enc = unsafe { f.CreateEncoder(container, std::ptr::null())? };
    unsafe { enc.Initialize(&stream, WICBitmapEncoderNoCache)? };
    let mut frame: Option<IWICBitmapFrameEncode> = None;
    let mut bag: Option<IPropertyBag2> = None;
    unsafe { enc.CreateNewFrame(&mut frame, &mut bag)? };
    let frame =
        frame.ok_or_else(|| crate::Error::InvalidImage("WIC hat keinen Frame geliefert".into()))?;
    if let Some(bag) = &bag {
        for (name, value) in options {
            let pb = PROPBAG2 {
                pstrName: PWSTR(name.as_ptr() as *mut u16),
                ..Default::default()
            };
            // Unknown options are not fatal: older WIC versions lack the
            // subsampling option, and quality alone still works.
            let _ = unsafe { bag.Write(1, &pb, value) };
        }
    }
    unsafe {
        frame.Initialize(bag.as_ref())?;
        frame.SetSize(w, h)?;
        frame.SetPixelFormat(&mut pixel_format)?;
        frame.WriteSource(src, std::ptr::null())?;
        frame.Commit()?;
        enc.Commit()?;
    }
    stream_bytes(&stream)
}

fn stream_bytes(stream: &IStream) -> Result<Vec<u8>> {
    // The HGLOBAL grows in blocks, so its size overstates the data; the
    // stream end position is the real length.
    let mut len = 0u64;
    unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut len))? };
    let hg = unsafe { GetHGlobalFromStream(stream)? };
    unsafe {
        let p = GlobalLock(hg) as *const u8;
        if p.is_null() {
            return Err(windows::core::Error::from_thread().into());
        }
        let v = std::slice::from_raw_parts(p, len as usize).to_vec();
        let _ = GlobalUnlock(hg);
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_respects_both_limits() {
        let l = ImageLimits::LLM;
        assert_eq!(fit(2880, 1800, &l), (1920, 1200));
        assert_eq!(fit(3840, 2160, &l), (1920, 1080));
        assert_eq!(fit(800, 600, &l), (800, 600), "never upscale");
        assert_eq!(fit(4000, 500, &l), (1920, 240));
        let (w, h) = fit(3000, 3000, &l);
        assert!(w as u64 * h as u64 <= l.max_pixels && w == h);
    }

    #[test]
    fn crop_of_a_frame_encodes_without_copy() {
        let (w, h) = (64u32, 48u32);
        let px = vec![200u8; (w * h * 4) as usize];
        // 16x8 crop at (10, 20): slice from its first pixel, frame stride.
        let start = (20 * w + 10) as usize * 4;
        let img = encode_bgra(&px[start..], 16, 8, w * 4, &ImageLimits::LENS).unwrap();
        assert_eq!((img.width, img.height), (16, 8));
        assert!(
            encode_bgra(&px[start..], 16, 40, w * 4, &ImageLimits::LENS).is_err(),
            "runs past the buffer"
        );
    }

    #[test]
    fn encode_synthetic_bgra_roundtrip() {
        let (w, h) = (3000u32, 1500u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = (i as u32 % w) as u8;
            p.copy_from_slice(&[x, 255 - x, 128, 0]);
        }
        let img = encode_bgra(&px, w, h, w * 4, &ImageLimits::LLM).unwrap();
        assert_eq!((img.width, img.height), (1920, 960));
        assert_eq!(&img.bytes[..3], &[0xFF, 0xD8, 0xFF], "JPEG SOI marker");
        assert!(img.data_url().starts_with("data:image/jpeg;base64,/9j/"));
    }
}
