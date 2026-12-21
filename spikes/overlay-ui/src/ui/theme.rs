//! Light/dark palettes and colour helpers.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

pub type Color = D2D1_COLOR_F;

pub const fn rgba(hex: u32, a: f32) -> Color {
    Color {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
}

pub fn with_alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

/// Parses "#RRGGBB" (the leading '#' is optional).
pub fn parse_hex(s: &str) -> Option<Color> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    u32::from_str_radix(s, 16).ok().map(|v| rgba(v, 1.0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

/// Reads the per-app theme the same way Settings > Personalisation does.
/// Defaults to dark when the value is missing (e.g. Windows Server).
pub fn system_mode() -> Mode {
    unsafe {
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        );
        if r.is_ok() && value != 0 { Mode::Light } else { Mode::Dark }
    }
}

/// Everything the scenes need to look right in one theme. Values follow the
/// Windows 11 Fluent tokens where an equivalent exists (text, strokes, fills);
/// the glow colours are the configurable "brand" part.
#[derive(Clone, Debug)]
pub struct Theme {
    pub mode: Mode,
    /// Dim over the frozen screenshot right after opening.
    pub dim: f32,
    /// Dim outside the selection once something is selected.
    pub dim_outside_selection: f32,
    pub glow: [Color; 4],
    /// Overall glow strength; light backgrounds need more alpha to read as "glow".
    pub glow_strength: f32,
    pub acrylic_tint: Color,
    pub acrylic_tint_opacity: f32,
    pub surface_stroke: Color,
    pub surface_highlight: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub hover_fill: Color,
    pub pressed_fill: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub on_accent: Color,
    pub shadow: Color,
    pub selection_frame: Color,
}

pub const GOOGLE_COLORS: [Color; 4] = [
    rgba(0x4285F4, 1.0), // blue
    rgba(0xEA4335, 1.0), // red
    rgba(0xFBBC04, 1.0), // yellow
    rgba(0x34A853, 1.0), // green
];

impl Theme {
    pub fn new(mode: Mode, glow: [Color; 4]) -> Self {
        match mode {
            Mode::Dark => Self {
                mode,
                dim: 0.30,
                dim_outside_selection: 0.58,
                glow,
                glow_strength: 1.0,
                acrylic_tint: rgba(0x202020, 1.0),
                acrylic_tint_opacity: 0.74,
                surface_stroke: rgba(0xFFFFFF, 0.09),
                surface_highlight: rgba(0xFFFFFF, 0.06),
                text_primary: rgba(0xFFFFFF, 1.0),
                text_secondary: rgba(0xFFFFFF, 0.79),
                hover_fill: rgba(0xFFFFFF, 0.085),
                pressed_fill: rgba(0xFFFFFF, 0.05),
                accent: rgba(0xA8C7FA, 1.0),
                accent_hover: rgba(0xBFD6FB, 1.0),
                on_accent: rgba(0x062E6F, 1.0),
                shadow: rgba(0x000000, 0.55),
                selection_frame: rgba(0xFFFFFF, 1.0),
            },
            Mode::Light => Self {
                mode,
                dim: 0.22,
                dim_outside_selection: 0.45,
                glow,
                glow_strength: 1.15,
                acrylic_tint: rgba(0xF3F3F3, 1.0),
                acrylic_tint_opacity: 0.78,
                surface_stroke: rgba(0x000000, 0.08),
                surface_highlight: rgba(0xFFFFFF, 0.65),
                text_primary: rgba(0x1A1A1A, 1.0),
                text_secondary: rgba(0x000000, 0.62),
                hover_fill: rgba(0x000000, 0.055),
                pressed_fill: rgba(0x000000, 0.035),
                accent: rgba(0x0B57D0, 1.0),
                accent_hover: rgba(0x1A63D8, 1.0),
                on_accent: rgba(0xFFFFFF, 1.0),
                shadow: rgba(0x000000, 0.28),
                selection_frame: rgba(0xFFFFFF, 1.0),
            },
        }
    }

    /// Cyclic colour ramp through the four glow colours, `u` in turns (wraps).
    /// Cosine blending instead of linear avoids visible "corners" in the ramp.
    pub fn glow_at(&self, u: f32) -> Color {
        let u = u.rem_euclid(1.0) * 4.0;
        let i = u.floor() as usize % 4;
        let f = u - u.floor();
        let f = 0.5 - 0.5 * (f * std::f32::consts::PI).cos();
        mix(self.glow[i], self.glow[(i + 1) % 4], f)
    }
}
