//! DirectWrite helpers. Text layouts are created once per label and reused
//! every frame; creating layouts is the expensive part of DirectWrite.

use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{HSTRING, Result};

use super::gfx::Gfx;

pub const FONT_TEXT: &str = "Segoe UI Variable Text";
pub const FONT_DISPLAY: &str = "Segoe UI Variable Display";
pub const FONT_ICONS: &str = "Segoe Fluent Icons";

pub mod icon {
    pub const SEARCH: &str = "\u{E721}";
    pub const COPY: &str = "\u{E8C8}";
    pub const PICTURE: &str = "\u{E8B9}";
    pub const MICROPHONE: &str = "\u{E720}";
    pub const SCREEN: &str = "\u{E7F4}";
    pub const CANCEL: &str = "\u{E711}";
}

pub fn format(gfx: &Gfx, family: &str, size: f32, weight: DWRITE_FONT_WEIGHT) -> Result<IDWriteTextFormat> {
    unsafe {
        let f = gfx.dwrite.CreateTextFormat(
            &HSTRING::from(family),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            &HSTRING::from("de-DE"),
        )?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(f)
    }
}

pub struct Label {
    pub layout: IDWriteTextLayout,
    pub width: f32,
    pub height: f32,
    /// Distance from layout top to the baseline, for optical alignment of
    /// icon glyphs and text that come from different fonts.
    pub baseline: f32,
}

pub fn label(gfx: &Gfx, fmt: &IDWriteTextFormat, s: &str) -> Result<Label> {
    unsafe {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let layout = gfx.dwrite.CreateTextLayout(&wide, fmt, 10_000.0, 1_000.0)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut m)?;
        let mut lm = [DWRITE_LINE_METRICS::default(); 1];
        let mut count = 0;
        let _ = layout.GetLineMetrics(Some(&mut lm), &mut count);
        Ok(Label { layout, width: m.widthIncludingTrailingWhitespace, height: m.height, baseline: lm[0].baseline })
    }
}
