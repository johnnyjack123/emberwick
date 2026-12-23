//! DirectWrite helpers: font families, the Fluent type ramp and cached labels.
//! Text layouts are created once per label and reused every frame; creating
//! layouts is the expensive part of DirectWrite.

use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{BOOL, HSTRING, Result};

use crate::gfx::Gfx;

pub const FONT_TEXT: &str = "Segoe UI Variable Text";
pub const FONT_SMALL: &str = "Segoe UI Variable Small";
pub const FONT_DISPLAY: &str = "Segoe UI Variable Display";
pub const FONT_ICONS: &str = "Segoe Fluent Icons";
/// Preferred code font; [`mono_family`] falls back to Consolas.
pub const FONT_MONO: &str = "Cascadia Mono";
pub const FONT_MONO_FALLBACK: &str = "Consolas";
/// Locale of text formats (line breaking, font fallback): the UI language.
pub fn locale() -> &'static str {
    pilotlight_core::i18n::lang().locale()
}

/// Segoe Fluent Icons code points used by the toolkit and the apps.
pub mod icon {
    pub const SEARCH: &str = "\u{E721}";
    pub const COPY: &str = "\u{E8C8}";
    pub const PICTURE: &str = "\u{E8B9}";
    pub const MICROPHONE: &str = "\u{E720}";
    pub const SCREEN: &str = "\u{E7F4}";
    pub const CANCEL: &str = "\u{E711}";
    pub const CHECK: &str = "\u{E73E}";
    pub const SEND: &str = "\u{E724}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const STOP: &str = "\u{E71A}";
    pub const OPEN_IN_NEW: &str = "\u{E8A7}";
    pub const CHEVRON_DOWN: &str = "\u{E70D}";
    pub const HISTORY: &str = "\u{E81C}";
    pub const REFRESH: &str = "\u{E72C}";
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Whether a font family is installed (system collection).
pub fn font_available(gfx: &Gfx, family: &str) -> bool {
    unsafe {
        let mut coll = None;
        if gfx
            .dwrite
            .GetSystemFontCollection(&mut coll, false)
            .is_err()
        {
            return false;
        }
        let Some(coll) = coll else { return false };
        let mut index = 0u32;
        let mut exists = BOOL(0);
        coll.FindFamilyName(&HSTRING::from(family), &mut index, &mut exists)
            .is_ok()
            && exists.as_bool()
    }
}

/// Cascadia Mono ships with Windows 11 22H2+; older installs only have Consolas.
pub fn mono_family(gfx: &Gfx) -> &'static str {
    if font_available(gfx, FONT_MONO) {
        FONT_MONO
    } else {
        FONT_MONO_FALLBACK
    }
}

/// Ascent and descent of a family's regular face, in ems.
pub fn font_extents(gfx: &Gfx, family: &str, weight: DWRITE_FONT_WEIGHT) -> Option<(f32, f32)> {
    unsafe {
        let mut coll = None;
        gfx.dwrite.GetSystemFontCollection(&mut coll, false).ok()?;
        let coll = coll?;
        let mut index = 0u32;
        let mut exists = BOOL(0);
        coll.FindFamilyName(&HSTRING::from(family), &mut index, &mut exists)
            .ok()?;
        if !exists.as_bool() {
            return None;
        }
        let fam = coll.GetFontFamily(index).ok()?;
        let font = fam
            .GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)
            .ok()?;
        let mut m = DWRITE_FONT_METRICS::default();
        font.GetMetrics(&mut m);
        let em = m.designUnitsPerEm as f32;
        Some((m.ascent as f32 / em, m.descent as f32 / em))
    }
}

/// One entry of the type ramp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub family: &'static str,
    pub size: f32,
    pub weight: DWRITE_FONT_WEIGHT,
    /// Uniform line height; `None` keeps the font's natural spacing.
    pub line_height: Option<f32>,
}

impl TextStyle {
    pub const fn new(
        family: &'static str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        line_height: f32,
    ) -> Self {
        Self {
            family,
            size,
            weight,
            line_height: Some(line_height),
        }
    }

    pub const fn weight(self, weight: DWRITE_FONT_WEIGHT) -> Self {
        Self { weight, ..self }
    }

    pub const fn size(self, size: f32, line_height: f32) -> Self {
        Self {
            size,
            line_height: Some(line_height),
            ..self
        }
    }
}

/// The Windows 11 type ramp.
pub mod ramp {
    use super::*;
    pub const CAPTION: TextStyle =
        TextStyle::new(FONT_SMALL, 12.0, DWRITE_FONT_WEIGHT_NORMAL, 16.0);
    pub const BODY: TextStyle = TextStyle::new(FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_NORMAL, 20.0);
    pub const BODY_STRONG: TextStyle =
        TextStyle::new(FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 20.0);
    pub const BODY_LARGE: TextStyle =
        TextStyle::new(FONT_TEXT, 18.0, DWRITE_FONT_WEIGHT_NORMAL, 24.0);
    pub const SUBTITLE: TextStyle =
        TextStyle::new(FONT_DISPLAY, 20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 28.0);
    pub const TITLE: TextStyle =
        TextStyle::new(FONT_DISPLAY, 28.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 36.0);
    pub const ICON: TextStyle = TextStyle {
        family: FONT_ICONS,
        size: 16.0,
        weight: DWRITE_FONT_WEIGHT_NORMAL,
        line_height: None,
    };
}

/// Text format without wrapping (labels).
pub fn format(
    gfx: &Gfx,
    family: &str,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> Result<IDWriteTextFormat> {
    unsafe {
        let f = gfx.dwrite.CreateTextFormat(
            &HSTRING::from(family),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            &HSTRING::from(locale()),
        )?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(f)
    }
}

/// Text format for a ramp style. With a line height the spacing is uniform
/// and the glyph box is centred in each line, which keeps baselines on a
/// fixed grid even when fonts are mixed (inline code in a paragraph).
pub fn format_style(gfx: &Gfx, style: &TextStyle, wrap: bool) -> Result<IDWriteTextFormat> {
    let f = format(gfx, style.family, style.size, style.weight)?;
    unsafe {
        if wrap {
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        }
        if let Some(lh) = style.line_height {
            let (asc, desc) = font_extents(gfx, style.family, style.weight).unwrap_or((0.93, 0.25));
            let content = (asc + desc) * style.size;
            let baseline = (lh - content) / 2.0 + asc * style.size;
            f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, lh, baseline)?;
        }
    }
    Ok(f)
}

/// A single-line text with its measurements.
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
        let wide = wide(s);
        let layout = gfx.dwrite.CreateTextLayout(&wide, fmt, 10_000.0, 1_000.0)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut m)?;
        let mut lm = [DWRITE_LINE_METRICS::default(); 1];
        let mut count = 0;
        let _ = layout.GetLineMetrics(Some(&mut lm), &mut count);
        Ok(Label {
            layout,
            width: m.widthIncludingTrailingWhitespace,
            height: m.height,
            baseline: lm[0].baseline,
        })
    }
}

/// Metrics of a laid-out text.
pub fn metrics(layout: &IDWriteTextLayout) -> DWRITE_TEXT_METRICS {
    let mut m = DWRITE_TEXT_METRICS::default();
    unsafe {
        let _ = layout.GetMetrics(&mut m);
    }
    m
}

/// Formats shared by the widgets, created once per process.
pub struct Fonts {
    pub caption: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub body_strong: IDWriteTextFormat,
    pub icon: IDWriteTextFormat,
    pub icon_small: IDWriteTextFormat,
    pub mono_family: &'static str,
}

impl Fonts {
    pub fn new(gfx: &Gfx) -> Result<Self> {
        Ok(Self {
            caption: format_style(gfx, &ramp::CAPTION, false)?,
            body: format_style(gfx, &ramp::BODY, false)?,
            body_strong: format_style(gfx, &ramp::BODY_STRONG, false)?,
            icon: format(gfx, FONT_ICONS, 16.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            icon_small: format(gfx, FONT_ICONS, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            mono_family: mono_family(gfx),
        })
    }
}
