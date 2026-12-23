//! Shared by the integration tests and the examples: local model paths and a
//! synthetic test image, so nothing depends on real screenshots.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use emberwick_core::files;
use emberwick_ocr::PaddleConfig;

const ORT_DLL: &str = "third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll";

/// Models and ONNX Runtime are not in the repo. `EMBERWICK_MODELS_DIR` and
/// `EMBERWICK_ORT_DLL` point at them; otherwise the first ancestor of this crate
/// that has them is used, which finds the main checkout from a worktree too.
/// Models fall back to where the app keeps them (`%LOCALAPPDATA%`).
/// The files need not exist; see [`paddle_config`].
pub fn paddle_paths() -> PaddleConfig {
    files::init_for_tests();
    let models = env_path("EMBERWICK_MODELS_DIR")
        .or_else(|| find_up("models/ocr").and_then(|p| p.parent().map(Path::to_path_buf)))
        .unwrap_or_else(emberwick_core::paths::models_dir);
    let ort = env_path("EMBERWICK_ORT_DLL").or_else(|| find_up(ORT_DLL)).unwrap_or_else(|| PathBuf::from(ORT_DLL));
    PaddleConfig::from_models_dir(ort, models)
}

/// [`paddle_paths`], or `None` if a file is missing.
pub fn paddle_config() -> Option<PaddleConfig> {
    let cfg = paddle_paths();
    let complete = [&cfg.ort_dylib, &cfg.det_model, &cfg.rec_model, &cfg.rec_dict].iter().all(files::is_file);
    complete.then_some(cfg)
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn find_up(rel: &str) -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|dir| dir.join(rel)).find(|p| files::exists(p).unwrap_or(false))
}

/// Renders `lines` in Segoe UI on white with grayscale antialiasing (like a
/// native-scale screenshot) and returns top-down BGRA pixels, width, height
/// and the top y of every line.
pub fn render_text(lines: &[&str], font_px: i32) -> (Vec<u8>, u32, u32, Vec<i32>) {
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::*;
    use windows::core::w;

    let pitch = font_px * 3 / 2;
    let (w, h) = (font_px * 28, pitch * lines.len() as i32 + font_px * 2);
    let mut tops = Vec::new();
    // SAFETY: plain GDI calls on objects created and released here; the DIB
    // section is copied out before it is deleted.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // negative = top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB section");
        let old = SelectObject(dc, bmp.into());
        let white = CreateSolidBrush(COLORREF(0x00FF_FFFF));
        FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, white);
        let _ = DeleteObject(white.into());

        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x0020_2020));
        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(dc, font.into());
        let mut y = font_px;
        for line in lines {
            let wide: Vec<u16> = line.encode_utf16().collect();
            let _ = TextOutW(dc, font_px, y, &wide);
            tops.push(y);
            y += pitch;
        }
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = GdiFlush();

        let len = (w * h * 4) as usize;
        let pixels = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        (pixels, w as u32, h as u32, tops)
    }
}
