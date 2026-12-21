//! Synthetic test picture drawn with GDI, so tests and Lens probes never
//! need a real screenshot or any user data.

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::core::w;

use crate::error::Result;

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

/// Renders a white canvas with a red "apple" and German text, returning
/// top-down BGRA pixels with opaque alpha.
pub fn render(width: u32, height: u32) -> Result<Vec<u8>> {
    let (w, h) = (width as i32, height as i32);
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
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(dc, bmp.into());

        let white = CreateSolidBrush(rgb(255, 255, 255));
        FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, white);
        let _ = DeleteObject(white.into());

        let null_pen = GetStockObject(NULL_PEN);
        let old_pen = SelectObject(dc, null_pen);
        let red = CreateSolidBrush(rgb(214, 40, 40));
        let old_brush = SelectObject(dc, red.into());
        let r = h / 4;
        let (cx, cy) = (w / 5, h / 2);
        let _ = Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
        let green = CreateSolidBrush(rgb(46, 160, 67));
        SelectObject(dc, green.into());
        let _ = Ellipse(dc, cx, cy - r - r / 3, cx + r / 2, cy - r + r / 6);
        let brown = CreateSolidBrush(rgb(110, 70, 40));
        SelectObject(dc, brown.into());
        let _ = RoundRect(dc, cx - r / 16, cy - r - r / 3, cx + r / 16, cy - r + r / 8, 4, 4);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        for b in [red, green, brown] {
            let _ = DeleteObject(b.into());
        }

        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, rgb(32, 32, 32));
        let x = w * 2 / 5;
        let lines: [(&str, i32, i32); 3] = [
            ("Testbild: Apfel", h / 9, 600),
            ("Größe: 42 cm – Äpfel & Übermaß", h / 16, 400),
            ("Circle to Search · Lens-Probe", h / 20, 400),
        ];
        let mut y = h / 4;
        for (text, size, weight) in lines {
            // Grayscale antialiasing: ClearType would add colour fringes that
            // do not exist on real screenshots taken at native scale.
            let font = CreateFontW(
                -size,
                0,
                0,
                0,
                weight,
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
            let of = SelectObject(dc, font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let _ = TextOutW(dc, x, y, &wide);
            SelectObject(dc, of);
            let _ = DeleteObject(font.into());
            y += size * 3 / 2;
        }
        let _ = GdiFlush();

        let len = (w * h * 4) as usize;
        let mut out = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        Ok(out)
    }
}
