//! Image decoding and scaling with WIC, as the runtime would do it: every
//! format Windows has a codec for, scaled straight to the model input.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IEnumUnknown,
};
use windows::core::{HSTRING, Interface};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    /// Stretch to exactly this size (SigLIP, Florence-2: no crop).
    Squash(u32, u32),
    /// Shortest side to `n`, then centre crop `n`×`n` (OpenCLIP).
    CropShort(u32),
}

impl Fit {
    pub fn out_size(self) -> (u32, u32) {
        match self {
            Fit::Squash(w, h) => (w, h),
            Fit::CropShort(n) => (n, n),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Interp {
    Linear,
    HighQualityCubic,
    Fant,
    /// Fant to twice the target straight from the frame (lets the JPEG decoder
    /// drop DCT detail), then high-quality cubic for the last step.
    TwoStage,
}

impl Interp {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "linear" => Interp::Linear,
            "hqcubic" => Interp::HighQualityCubic,
            "fant" => Interp::Fant,
            "twostage" => Interp::TwoStage,
            _ => anyhow::bail!("unknown interpolation {s} (linear | hqcubic | fant | twostage)"),
        })
    }

    fn mode(self) -> WICBitmapInterpolationMode {
        match self {
            Interp::Linear => WICBitmapInterpolationModeLinear,
            Interp::HighQualityCubic | Interp::TwoStage => WICBitmapInterpolationModeHighQualityCubic,
            Interp::Fant => WICBitmapInterpolationModeFant,
        }
    }
}

/// RGB, 8 bit, top-down, stride `width * 3`.
pub struct Rgb {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// One factory per thread; COM stays initialised for the thread's lifetime.
pub struct Wic {
    f: IWICImagingFactory,
}

impl Wic {
    pub fn new() -> Result<Self> {
        // SAFETY: plain calls; COM stays initialised until the thread ends, which is fine for a tool.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let f = CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER)?;
            Ok(Self { f })
        }
    }

    fn frame(&self, path: &Path) -> Result<IWICBitmapFrameDecode> {
        // SAFETY: WIC objects are used on the thread that created them.
        unsafe {
            let dec = self
                .f
                .CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
                .with_context(|| format!("decode {}", path.display()))?;
            Ok(dec.GetFrame(0)?)
        }
    }

    pub fn size(&self, path: &Path) -> Result<(u32, u32)> {
        let fr = self.frame(path)?;
        let (mut w, mut h) = (0, 0);
        // SAFETY: valid out-pointers.
        unsafe { fr.GetSize(&mut w, &mut h)? };
        Ok((w, h))
    }

    /// Decodes and scales to the model input. Scaling the frame directly lets
    /// the JPEG decoder skip DCT detail it does not need.
    pub fn load(&self, path: &Path, fit: Fit, interp: Interp) -> Result<Rgb> {
        let fr = self.frame(path)?;
        // SAFETY: WIC objects are used on the thread that created them; buffers are sized for the copy.
        unsafe {
            let (mut w, mut h) = (0u32, 0u32);
            fr.GetSize(&mut w, &mut h)?;
            let (sw, sh, rect) = match fit {
                Fit::Squash(tw, th) => (tw, th, None),
                Fit::CropShort(n) => {
                    let s = n as f64 / w.min(h) as f64;
                    let (sw, sh) = (((w as f64 * s).round() as u32).max(n), ((h as f64 * s).round() as u32).max(n));
                    let r = WICRect { X: ((sw - n) / 2) as i32, Y: ((sh - n) / 2) as i32, Width: n as i32, Height: n as i32 };
                    (sw, sh, Some(r))
                }
            };
            let scaler = self.f.CreateBitmapScaler()?;
            let (iw, ih) = (sw * 2, sh * 2);
            if interp == Interp::TwoStage && iw < w && ih < h {
                let first = self.f.CreateBitmapScaler()?;
                first.Initialize(&fr, iw, ih, WICBitmapInterpolationModeFant)?;
                scaler.Initialize(&first, sw, sh, interp.mode())?;
            } else {
                scaler.Initialize(&fr, sw, sh, interp.mode())?;
            }
            let conv = self.f.CreateFormatConverter()?;
            conv.Initialize(&scaler, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let (ow, oh) = fit.out_size();
            let mut data = vec![0u8; (ow * 3 * oh) as usize];
            let prc = rect.as_ref().map_or(std::ptr::null(), |r| r as *const WICRect);
            conv.CopyPixels(prc, ow * 3, &mut data)?;
            Ok(Rgb { data, width: ow, height: oh })
        }
    }

    /// Full-resolution decode to RGB (for timing only).
    pub fn decode_full(&self, path: &Path) -> Result<Rgb> {
        let fr = self.frame(path)?;
        // SAFETY: as in `load`.
        unsafe {
            let (mut w, mut h) = (0u32, 0u32);
            fr.GetSize(&mut w, &mut h)?;
            let conv = self.f.CreateFormatConverter()?;
            conv.Initialize(&fr, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let mut data = vec![0u8; (w * 3 * h) as usize];
            conv.CopyPixels(std::ptr::null(), w * 3, &mut data)?;
            Ok(Rgb { data, width: w, height: h })
        }
    }

    /// EXIF orientation (1..8) if the file has one.
    pub fn orientation(&self, path: &Path) -> Option<u16> {
        let fr = self.frame(path).ok()?;
        // SAFETY: the PROPVARIANT is read only when the query succeeded.
        unsafe {
            let q = fr.GetMetadataQueryReader().ok()?;
            for name in ["/app1/ifd/{ushort=274}", "System.Photo.Orientation"] {
                let mut v = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
                if q.GetMetadataByName(&HSTRING::from(name), &mut v).is_ok()
                    && let Ok(o) = u16::try_from(&v)
                {
                    return Some(o);
                }
            }
            None
        }
    }

    /// Re-encodes `src` with the codec for `container` (e.g. HEIF) to `dst`.
    pub fn encode(&self, src: &Path, dst: &Path, container: &windows::core::GUID) -> Result<()> {
        let fr = self.frame(src)?;
        // SAFETY: as in `load`; every out-parameter is checked before use.
        unsafe {
            let stream = self.f.CreateStream()?;
            stream.InitializeFromFilename(&HSTRING::from(dst.as_os_str()), GENERIC_WRITE.0)?;
            let enc = self.f.CreateEncoder(container, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut props) = (None, None);
            enc.CreateNewFrame(&mut frame, &mut props)?;
            let frame = frame.ok_or_else(|| anyhow!("no frame"))?;
            frame.Initialize(props.as_ref())?;
            let (mut w, mut h) = (0u32, 0u32);
            fr.GetSize(&mut w, &mut h)?;
            frame.SetSize(w, h)?;
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WriteSource(&fr, std::ptr::null())?;
            frame.Commit()?;
            enc.Commit()?;
        }
        Ok(())
    }

    /// (friendly name, file extensions) of every installed decoder or encoder.
    pub fn codecs(&self, encoders: bool) -> Result<Vec<(String, String)>> {
        let kind = if encoders { WICEncoder } else { WICDecoder };
        let mut out = Vec::new();
        // SAFETY: enumerator items are released by `Option<IUnknown>` drops; string buffers are sized by the first call.
        unsafe {
            let en: IEnumUnknown = self.f.CreateComponentEnumerator(kind.0 as u32, WICComponentEnumerateDefault.0 as u32)?;
            loop {
                let mut item = [None];
                let mut got = 0u32;
                if en.Next(&mut item, Some(&mut got)).is_err() || got == 0 {
                    break;
                }
                let Some(unk) = item[0].take() else { break };
                let info: IWICBitmapCodecInfo = unk.cast()?;
                let name = read_str(|b, n| info.GetFriendlyName(b, n));
                let ext = read_str(|b, n| info.GetFileExtensions(b, n));
                out.push((name, ext));
            }
        }
        Ok(out)
    }
}

fn read_str(f: impl Fn(&mut [u16], *mut u32) -> windows::core::Result<()>) -> String {
    let mut n = 0u32;
    let _ = f(&mut [], &mut n);
    let mut buf = vec![0u16; n as usize];
    if f(&mut buf, &mut n).is_err() {
        return String::new();
    }
    String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string()
}

/// Normalised CHW floats: `(x / 255 - mean) / std` per channel.
pub fn to_chw(img: &Rgb, mean: [f32; 3], std: [f32; 3], out: &mut Vec<f32>) {
    let n = (img.width * img.height) as usize;
    let base = out.len();
    out.resize(base + 3 * n, 0.0);
    for c in 0..3 {
        let (m, s) = (mean[c], std[c]);
        let dst = &mut out[base + c * n..base + (c + 1) * n];
        for (i, d) in dst.iter_mut().enumerate() {
            *d = (img.data[i * 3 + c] as f32 / 255.0 - m) / s;
        }
    }
}
