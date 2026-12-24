//! Photos to model input with WIC: every format Windows has a codec for, scaled
//! straight to 224×224 and turned upright, plus the few metadata worth keeping.
//!
//! Measured in `spikes/photo-search` ("Bilder laden"):
//! - The scaler sits on the frame, so the JPEG decoder drops DCT detail it does not
//!   need. Fant down to twice the target, then high-quality cubic (`TwoStage`): as fast
//!   as Fant (12 MP JPEG ~50 ms) and as exact as cubic alone.
//! - WIC does not apply the EXIF orientation; this module does, after scaling (the
//!   model input is square, so turning the small image is the same and costs nothing).
//! - HEIC needs the HEVC Video Extensions from the Store; without them decoding fails,
//!   and the photo is skipped with that reason instead of stopping the sync.
//!
//! Files are opened for reading only (`GENERIC_READ`); nothing is ever written to them.

use std::path::Path;

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory2, GUID_WICPixelFormat24bppRGB, IWICBitmapDecoder, IWICBitmapFrameDecode,
    IWICBitmapSource, IWICImagingFactory, IWICMetadataQueryReader, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapInterpolationModeHighQualityCubic, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::{VT_FILETIME, VT_LPSTR, VT_LPWSTR};
use windows::core::{HSTRING, Interface};

use emberwick_core::files;

/// Side of the square model input.
pub const SIZE: u32 = 224;
/// Smaller images (icons, emoji, spacers) are not photos worth searching.
pub const MIN_SIDE: u32 = 64;

/// Why a photo was not embedded; kept in the index so the next sync does not try
/// again until the file changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Skip {
    /// HEIC/HEIF, which Windows decodes only with the HEVC Video Extensions.
    HeicCodec,
    /// No decoder for the format (RAW or JPEG XL without their Store extension, AVIF
    /// without the AV1 extension).
    Codec,
    /// Smaller than [`MIN_SIDE`] on a side.
    TooSmall,
    /// Damaged, or not an image after all.
    Unreadable,
}

impl Skip {
    pub const ALL: [Skip; 4] = [Skip::HeicCodec, Skip::Codec, Skip::TooSmall, Skip::Unreadable];

    pub fn as_str(self) -> &'static str {
        match self {
            Skip::HeicCodec => "heic_codec",
            Skip::Codec => "codec",
            Skip::TooSmall => "too_small",
            Skip::Unreadable => "unreadable",
        }
    }

    pub fn parse(s: &str) -> Option<Skip> {
        Skip::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// Why decoding failed.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// Recorded: the photo is skipped until it changes.
    Skip(Skip, String),
    /// Gone, locked or not readable right now: the next sync tries again.
    Later(String),
}

/// One photo, ready for the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// RGB, `SIZE`×`SIZE`, upright, stride `SIZE * 3`.
    pub rgb: Vec<u8>,
    /// Size of the original, upright.
    pub width: u32,
    pub height: u32,
    /// EXIF date taken as written by the camera (local time, no zone):
    /// `2024-06-01T12:34:56`.
    pub taken: Option<String>,
    /// Make and model, e.g. `Apple iPhone 13`; empty if unknown.
    pub camera: String,
}

/// File types the sync treats as photos (by extension, lower case).
pub const EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "heic", "heif", "hif", "avif", "webp", "jxl", "tif", "tiff", "bmp", "gif",
    // RAW, through the Raw Image Extension.
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "rwl", "pef", "srw", "x3f",
    "3fr", "erf", "kdc", "mrw", "mos", "iiq",
];

/// Formats Windows always decodes itself: a failure there means a damaged file.
const BUILT_IN: &[&str] = &["jpg", "jpeg", "jpe", "jfif", "png", "tif", "tiff", "bmp", "gif"];
const HEIF: &[&str] = &["heic", "heif", "hif"];

pub fn is_raw(ext: &str) -> bool {
    EXTENSIONS.iter().position(|e| *e == ext).is_some_and(|i| i >= 15)
}

pub fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then(|| ext.to_ascii_lowercase())
}

pub fn is_photo(name: &str) -> bool {
    extension(name).is_some_and(|x| EXTENSIONS.contains(&x.as_str()))
}

/// COM for the thread that decodes; balanced when dropped.
struct Com(bool);

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx in `Wic::new`.
            unsafe { CoUninitialize() };
        }
    }
}

/// A WIC factory for one thread.
pub struct Wic {
    f: IWICImagingFactory,
    _com: Com,
}

const ACCESS_DENIED: u32 = 0x8007_0005;
const SHARING_VIOLATION: u32 = 0x8007_0020;
const LOCK_VIOLATION: u32 = 0x8007_0021;
const FILE_NOT_FOUND: u32 = 0x8007_0002;
const PATH_NOT_FOUND: u32 = 0x8007_0003;

fn transient(e: &windows::core::Error) -> bool {
    let code = e.code().0 as u32;
    [ACCESS_DENIED, SHARING_VIOLATION, LOCK_VIOLATION, FILE_NOT_FOUND, PATH_NOT_FOUND].contains(&code)
}

impl Wic {
    pub fn new() -> Result<Wic, String> {
        // Leaving must not tear the apartment down under another thread.
        emberwick_core::com::keep_mta();
        // SAFETY: plain calls; COM stays initialised while the factory lives.
        unsafe {
            let com = Com(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
            let f = CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.message())?;
            Ok(Wic { f, _com: com })
        }
    }

    /// Decodes `path` for the model. The caller holds read access to its folder.
    pub fn decode(&self, path: &Path) -> Result<Decoded, Failure> {
        let ext = extension(&path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()).unwrap_or_default();
        // WIC opens the file itself; the guard decides first, like for every other open.
        files::check(files::Op::Read, path).map_err(|e| Failure::Later(e.to_string()))?;
        let classify = |e: windows::core::Error| -> Failure {
            if transient(&e) {
                Failure::Later(e.message())
            } else if HEIF.contains(&ext.as_str()) {
                Failure::Skip(Skip::HeicCodec, e.message())
            } else if BUILT_IN.contains(&ext.as_str()) {
                Failure::Skip(Skip::Unreadable, e.message())
            } else {
                Failure::Skip(Skip::Codec, e.message())
            }
        };
        // SAFETY: WIC objects are used on the thread that created them; every buffer is
        // sized for its copy.
        unsafe {
            let decoder: IWICBitmapDecoder = self
                .f
                .CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
                .map_err(classify)?;
            let frame: IWICBitmapFrameDecode = decoder.GetFrame(0).map_err(classify)?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h).map_err(classify)?;
            if w.min(h) < MIN_SIDE {
                return Err(Failure::Skip(Skip::TooSmall, format!("{w}×{h}")));
            }
            let meta = frame.GetMetadataQueryReader().ok();
            let orientation = meta.as_ref().and_then(orientation).unwrap_or(1);
            // A RAW file usually carries a full-size JPEG preview, far cheaper than
            // developing the raw data for 224 pixels.
            let preview: Option<IWICBitmapSource> = is_raw(&ext)
                .then(|| decoder.GetPreview().ok())
                .flatten()
                .filter(|p| {
                    let (mut pw, mut ph) = (0u32, 0u32);
                    p.GetSize(&mut pw, &mut ph).is_ok() && pw.min(ph) >= SIZE
                });
            let source: IWICBitmapSource = match preview {
                Some(p) => p,
                None => frame.cast().map_err(classify)?,
            };
            let (mut sw, mut sh) = (0u32, 0u32);
            source.GetSize(&mut sw, &mut sh).map_err(classify)?;
            let last = self.f.CreateBitmapScaler().map_err(classify)?;
            let twice = SIZE * 2;
            if twice < sw && twice < sh {
                let first = self.f.CreateBitmapScaler().map_err(classify)?;
                first.Initialize(&source, twice, twice, WICBitmapInterpolationModeFant).map_err(classify)?;
                last.Initialize(&first, SIZE, SIZE, WICBitmapInterpolationModeHighQualityCubic).map_err(classify)?;
            } else {
                last.Initialize(&source, SIZE, SIZE, WICBitmapInterpolationModeHighQualityCubic).map_err(classify)?;
            }
            let conv = self.f.CreateFormatConverter().map_err(classify)?;
            conv.Initialize(&last, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                .map_err(classify)?;
            let mut rgb = vec![0u8; (SIZE * 3 * SIZE) as usize];
            conv.CopyPixels(std::ptr::null(), SIZE * 3, &mut rgb).map_err(classify)?;
            let (rgb, _) = orient(&rgb, SIZE, SIZE, orientation);
            let (width, height) = if (5..=8).contains(&orientation) { (h, w) } else { (w, h) };
            Ok(Decoded {
                rgb,
                width,
                height,
                taken: meta.as_ref().and_then(date_taken),
                camera: meta.as_ref().map(camera).unwrap_or_default(),
            })
        }
    }
}

/// One metadata value by any of `names`, the first that answers.
fn query(q: &IWICMetadataQueryReader, names: &[&str]) -> Option<PROPVARIANT> {
    for name in names {
        let mut v = PROPVARIANT::default();
        // SAFETY: the PROPVARIANT is owned here and cleared by its Drop.
        if unsafe { q.GetMetadataByName(&HSTRING::from(*name), &mut v) }.is_ok() {
            return Some(v);
        }
    }
    None
}

fn text(v: &PROPVARIANT) -> Option<String> {
    // SAFETY: the union member read matches the type tag; the strings are owned by the
    // PROPVARIANT and NUL-terminated.
    let s = unsafe {
        let inner = &v.Anonymous.Anonymous;
        match inner.vt {
            VT_LPSTR if !inner.Anonymous.pszVal.is_null() => {
                // EXIF ASCII; Latin-1 at worst, which this keeps readable.
                inner.Anonymous.pszVal.as_bytes().iter().map(|&b| b as char).collect::<String>()
            }
            VT_LPWSTR if !inner.Anonymous.pwszVal.is_null() => inner.Anonymous.pwszVal.to_string().ok()?,
            _ => return None,
        }
    };
    let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
    (!s.is_empty()).then_some(s)
}

/// EXIF orientation 1…8 (JPEG, TIFF and RAW paths, then the photo policy that also
/// covers HEIF).
fn orientation(q: &IWICMetadataQueryReader) -> Option<u16> {
    let v = query(q, &["/app1/ifd/{ushort=274}", "/ifd/{ushort=274}", "System.Photo.Orientation"])?;
    u16::try_from(&v).ok().filter(|o| (1..=8).contains(o))
}

fn date_taken(q: &IWICMetadataQueryReader) -> Option<String> {
    if let Some(v) = query(q, &["/app1/ifd/exif/{ushort=36867}", "/ifd/exif/{ushort=36867}"])
        && let Some(s) = text(&v)
        && let Some(iso) = exif_date(&s)
    {
        return Some(iso);
    }
    let v = query(q, &["System.Photo.DateTaken"])?;
    // SAFETY: the union member is read only for its type tag.
    unsafe {
        if v.Anonymous.Anonymous.vt != VT_FILETIME {
            return None;
        }
        let ft = v.Anonymous.Anonymous.Anonymous.filetime;
        filetime_iso(((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64)
    }
}

/// `2024:06:01 12:34:56` → `2024-06-01T12:34:56`; `None` for the blanks some cameras write.
pub fn exif_date(s: &str) -> Option<String> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b':' || b[7] != b':' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| s.get(r).filter(|p| p.bytes().all(|c| c.is_ascii_digit()));
    let (y, mo, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hh, mm, ss) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if y == "0000" || mo == "00" || d == "00" {
        return None;
    }
    Some(format!("{y}-{mo}-{d}T{hh}:{mm}:{ss}"))
}

/// The photo policy's FILETIME is the EXIF wall time read as UTC; turned back into
/// the same wall time.
fn filetime_iso(ft: u64) -> Option<String> {
    const UNIX_EPOCH_FT: u64 = 116_444_736_000_000_000;
    let secs = ft.checked_sub(UNIX_EPOCH_FT)? / 10_000_000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil(days);
    Some(format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", rem / 3600, rem / 60 % 60, rem % 60))
}

/// Days since 1970-01-01 to (year, month, day) (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn camera(q: &IWICMetadataQueryReader) -> String {
    let get = |names: &[&str]| query(q, names).as_ref().and_then(text).unwrap_or_default();
    let make = get(&["/app1/ifd/{ushort=271}", "/ifd/{ushort=271}", "System.Photo.CameraManufacturer"]);
    let model = get(&["/app1/ifd/{ushort=272}", "/ifd/{ushort=272}", "System.Photo.CameraModel"]);
    join_camera(&make, &model)
}

/// "Apple" + "iPhone 13" → "Apple iPhone 13"; a model that already names its maker
/// ("Canon EOS R6" from "Canon") stays as it is.
pub fn join_camera(make: &str, model: &str) -> String {
    let (make, model) = (make.trim(), model.trim());
    let first = make.split_whitespace().next().unwrap_or("");
    let s = if model.is_empty() {
        make.to_string()
    } else if make.is_empty() || model.to_lowercase().starts_with(&first.to_lowercase()) {
        model.to_string()
    } else {
        format!("{first} {model}")
    };
    s.chars().filter(|c| !c.is_control()).take(80).collect()
}

/// Turns an RGB image upright by its EXIF orientation; returns it with its new width.
pub fn orient(rgb: &[u8], w: u32, h: u32, orientation: u16) -> (Vec<u8>, u32) {
    let (w, h) = (w as usize, h as usize);
    if !(2..=8).contains(&orientation) {
        return (rgb.to_vec(), w as u32);
    }
    let swap = orientation >= 5;
    let (ow, oh) = if swap { (h, w) } else { (w, h) };
    let mut out = vec![0u8; rgb.len()];
    for y in 0..oh {
        for x in 0..ow {
            // Where the output pixel (x, y) comes from in the stored image.
            let (sx, sy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let (d, s) = ((y * ow + x) * 3, (sy * w + sx) * 3);
            out[d..d + 3].copy_from_slice(&rgb[s..s + 3]);
        }
    }
    (out, ow as u32)
}

/// Normalised CHW floats as SigLIP expects them: `x / 127.5 - 1` per channel.
pub fn to_chw(rgb: &[u8]) -> Vec<f32> {
    let n = rgb.len() / 3;
    let mut out = vec![0f32; rgb.len()];
    for c in 0..3 {
        for i in 0..n {
            out[c * n + i] = rgb[i * 3 + c] as f32 / 127.5 - 1.0;
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use emberwick_core::files::TestDir;
    use windows::Win32::Graphics::Imaging::{
        GUID_ContainerFormatJpeg, GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR, WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;

    /// Writes a `w`×`h` image whose four quadrants are red, green, blue and white
    /// (top-left, top-right, bottom-left, bottom-right as stored), with EXIF
    /// `orientation` if given. JPEG unless `png`.
    pub fn write_quadrants(path: &Path, w: u32, h: u32, orientation: Option<u16>, png: bool) {
        let mut bgr = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let px: [u8; 3] = match (x < w / 2, y < h / 2) {
                    (true, true) => [0, 0, 255],
                    (false, true) => [0, 255, 0],
                    (true, false) => [255, 0, 0],
                    (false, false) => [255, 255, 255],
                };
                let i = ((y * w + x) * 3) as usize;
                bgr[i..i + 3].copy_from_slice(&px);
            }
        }
        write_bgr(path, w, h, &bgr, orientation, png);
    }

    /// Encodes BGR pixels into memory with WIC and writes the bytes through the guard.
    pub fn write_bgr(path: &Path, w: u32, h: u32, bgr: &[u8], orientation: Option<u16>, png: bool) {
        let wic = Wic::new().unwrap();
        // SAFETY: test-only WIC calls on this thread with buffers that outlive them.
        let bytes = unsafe {
            let stream = windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal(
                windows::Win32::Foundation::HGLOBAL::default(),
                true,
            )
            .unwrap();
            let container = if png { GUID_ContainerFormatPng } else { GUID_ContainerFormatJpeg };
            let enc = wic.f.CreateEncoder(&container, std::ptr::null()).unwrap();
            enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let mut frame = None;
            let mut props: Option<IPropertyBag2> = None;
            enc.CreateNewFrame(&mut frame, &mut props).unwrap();
            let frame = frame.unwrap();
            frame.Initialize(props.as_ref()).unwrap();
            frame.SetSize(w, h).unwrap();
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut fmt).unwrap();
            if let Some(o) = orientation {
                let writer = frame.GetMetadataQueryWriter().unwrap();
                // EXIF orientation is a SHORT; the u16 conversion keeps that type.
                let mut v = PROPVARIANT::default();
                (*v.Anonymous.Anonymous).vt = windows::Win32::System::Variant::VT_UI2;
                (*v.Anonymous.Anonymous).Anonymous.uiVal = o;
                writer.SetMetadataByName(&HSTRING::from("/app1/ifd/{ushort=274}"), &v).unwrap();
                let lp = std::ffi::CString::new("2024:06:01 12:34:56").unwrap();
                let mut dv = PROPVARIANT::default();
                (*dv.Anonymous.Anonymous).vt = VT_LPSTR;
                (*dv.Anonymous.Anonymous).Anonymous.pszVal = windows::core::PSTR(lp.as_ptr() as *mut u8);
                writer.SetMetadataByName(&HSTRING::from("/app1/ifd/exif/{ushort=36867}"), &dv).unwrap();
                // The CString owns the text; the PROPVARIANT must not free it.
                std::mem::forget(dv);
            }
            frame.WritePixels(h, w * 3, bgr).unwrap();
            frame.Commit().unwrap();
            enc.Commit().unwrap();
            let hglobal = windows::Win32::System::Com::StructuredStorage::GetHGlobalFromStream(&stream).unwrap();
            let size = windows::Win32::System::Memory::GlobalSize(hglobal);
            let ptr = windows::Win32::System::Memory::GlobalLock(hglobal) as *const u8;
            let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
            let _ = windows::Win32::System::Memory::GlobalUnlock(hglobal);
            bytes
        };
        if let Some(parent) = path.parent() {
            files::create_dirs(parent).unwrap();
        }
        files::write(path, bytes).unwrap();
    }

    /// Colour of the output pixel near (x, y) in quarters of the image: 0 red, 1 green,
    /// 2 blue, 3 white.
    fn colour(d: &Decoded, qx: u32, qy: u32) -> u8 {
        let (x, y) = (SIZE / 4 + qx * SIZE / 2, SIZE / 4 + qy * SIZE / 2);
        let i = ((y * SIZE + x) * 3) as usize;
        let [r, g, b] = [d.rgb[i], d.rgb[i + 1], d.rgb[i + 2]];
        match (r > 128, g > 128, b > 128) {
            (true, false, false) => 0,
            (false, true, false) => 1,
            (false, false, true) => 2,
            (true, true, true) => 3,
            other => panic!("unexpected colour {other:?} ({r}, {g}, {b})"),
        }
    }

    #[test]
    fn orient_maps_every_exif_case() {
        // 3×2: pixel values are their stored index.
        let rgb: Vec<u8> = (0..6u8).flat_map(|i| [i, i, i]).collect();
        let pick = |o: u16| {
            let (out, w) = orient(&rgb, 3, 2, o);
            (out.chunks(3).map(|p| p[0]).collect::<Vec<u8>>(), w)
        };
        // Stored:  0 1 2
        //          3 4 5
        assert_eq!(pick(1), (vec![0, 1, 2, 3, 4, 5], 3));
        assert_eq!(pick(2), (vec![2, 1, 0, 5, 4, 3], 3));
        assert_eq!(pick(3), (vec![5, 4, 3, 2, 1, 0], 3));
        assert_eq!(pick(4), (vec![3, 4, 5, 0, 1, 2], 3));
        assert_eq!(pick(5), (vec![0, 3, 1, 4, 2, 5], 2));
        assert_eq!(pick(6), (vec![3, 0, 4, 1, 5, 2], 2));
        assert_eq!(pick(7), (vec![5, 2, 4, 1, 3, 0], 2));
        assert_eq!(pick(8), (vec![2, 5, 1, 4, 0, 3], 2));
    }

    #[test]
    fn jpegs_come_upright_with_their_metadata() {
        let dir = TestDir::new("photo-decode");
        let wic = Wic::new().unwrap();
        // Stored landscape 320×240; orientation 6 means "turn 90° clockwise to view".
        let plain = dir.join("plain.jpg");
        let turned = dir.join("turned.jpg");
        write_quadrants(&plain, 320, 240, None, false);
        write_quadrants(&turned, 320, 240, Some(6), false);
        let d = wic.decode(&plain).unwrap();
        assert_eq!((d.width, d.height), (320, 240));
        assert_eq!(d.rgb.len(), (SIZE * SIZE * 3) as usize);
        assert_eq!([colour(&d, 0, 0), colour(&d, 1, 0), colour(&d, 0, 1), colour(&d, 1, 1)], [0, 1, 2, 3]);
        assert_eq!(d.taken, None);

        let d = wic.decode(&turned).unwrap();
        assert_eq!((d.width, d.height), (240, 320), "portrait after turning");
        // Turned clockwise: blue (bottom-left) is now top-left, red top-right.
        assert_eq!([colour(&d, 0, 0), colour(&d, 1, 0), colour(&d, 0, 1), colour(&d, 1, 1)], [2, 0, 3, 1]);
        assert_eq!(d.taken.as_deref(), Some("2024-06-01T12:34:56"));

        for (o, want) in [(3u16, [3, 2, 1, 0]), (8, [1, 3, 0, 2])] {
            let p = dir.join(format!("o{o}.jpg"));
            write_quadrants(&p, 320, 240, Some(o), false);
            let d = wic.decode(&p).unwrap();
            assert_eq!([colour(&d, 0, 0), colour(&d, 1, 0), colour(&d, 0, 1), colour(&d, 1, 1)], want, "orientation {o}");
        }
        // Large images go through both scaling stages.
        let big = dir.join("big.png");
        write_quadrants(&big, 1200, 900, None, true);
        let d = wic.decode(&big).unwrap();
        assert_eq!((d.width, d.height), (1200, 900));
        assert_eq!(colour(&d, 1, 1), 3);
    }

    #[test]
    fn bad_files_are_skipped_with_a_reason() {
        let dir = TestDir::new("photo-decode-bad");
        let wic = Wic::new().unwrap();
        let tiny = dir.join("icon.png");
        write_quadrants(&tiny, 48, 48, None, true);
        assert!(matches!(wic.decode(&tiny), Err(Failure::Skip(Skip::TooSmall, _))));
        files::write(dir.join("kaputt.jpg"), b"kein Bild").unwrap();
        assert!(matches!(wic.decode(&dir.join("kaputt.jpg")), Err(Failure::Skip(Skip::Unreadable, _))));
        files::write(dir.join("handy.heic"), b"kein HEIC").unwrap();
        assert!(matches!(wic.decode(&dir.join("handy.heic")), Err(Failure::Skip(Skip::HeicCodec, _))));
        files::write(dir.join("kamera.cr3"), b"kein RAW").unwrap();
        assert!(matches!(wic.decode(&dir.join("kamera.cr3")), Err(Failure::Skip(Skip::Codec, _))));
        assert!(matches!(wic.decode(&dir.join("weg.jpg")), Err(Failure::Later(_))));
        for s in Skip::ALL {
            assert_eq!(Skip::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn metadata_helpers() {
        assert_eq!(exif_date("2023:12:24 18:05:00").as_deref(), Some("2023-12-24T18:05:00"));
        assert_eq!(exif_date("0000:00:00 00:00:00"), None);
        assert_eq!(exif_date("    :  :     :  :  "), None);
        assert_eq!(filetime_iso(133_479_147_000_000_000).as_deref(), Some("2023-12-24T18:05:00"));
        assert_eq!(join_camera("Apple", "iPhone 13"), "Apple iPhone 13");
        assert_eq!(join_camera("Canon", "Canon EOS R6"), "Canon EOS R6");
        assert_eq!(join_camera("NIKON CORPORATION", "NIKON Z 6"), "NIKON Z 6");
        assert_eq!(join_camera("", ""), "");
        assert!(is_photo("IMG_0001.HEIC") && is_photo("a.cr3") && !is_photo("notiz.md") && !is_photo(".jpg"));
        assert!(is_raw("cr3") && is_raw("dng") && !is_raw("gif") && !is_raw("jpg"));
        let chw = to_chw(&[255, 0, 128, 0, 255, 0]);
        assert_eq!(chw.len(), 6);
        assert!((chw[0] - 1.0).abs() < 1e-6 && (chw[1] + 1.0).abs() < 1e-6 && (chw[2] + 1.0).abs() < 1e-6);
    }
}
