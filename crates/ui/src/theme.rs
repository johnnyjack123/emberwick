//! Light/dark palettes, the system accent colour and the design tokens.
//!
//! Colour values follow the Windows 11 (WinUI 3) theme resources so the hand
//! drawn controls sit next to system UI without looking foreign. Names mirror
//! the WinUI resource keys (`ControlFillColorDefault` -> `control_fill`).

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::core::{PCWSTR, w};

pub type Color = D2D1_COLOR_F;

pub const fn rgba(hex: u32, a: f32) -> Color {
    Color {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
}

pub const fn with_alpha(c: Color, a: f32) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a,
    }
}

/// Multiplies the alpha (fading a colour that may already be translucent).
pub fn fade(c: Color, k: f32) -> Color {
    Color { a: c.a * k, ..c }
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
    let v = read_dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    );
    if v.unwrap_or(0) != 0 {
        Mode::Light
    } else {
        Mode::Dark
    }
}

/// Whether the user enabled "Transparency effects". Acrylic must fall back
/// to a solid colour when this is off.
pub fn transparency_enabled() -> bool {
    read_dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("EnableTransparency"),
    )
    .unwrap_or(1)
        != 0
}

fn read_dword(key: PCWSTR, value: PCWSTR) -> Option<u32> {
    unsafe {
        let mut v: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        );
        r.is_ok().then_some(v)
    }
}

/// The seven shades Windows derives from the user's accent colour.
#[derive(Clone, Copy, Debug)]
pub struct AccentPalette {
    pub light3: Color,
    pub light2: Color,
    pub light1: Color,
    pub base: Color,
    pub dark1: Color,
    pub dark2: Color,
    pub dark3: Color,
}

impl AccentPalette {
    /// WinUI's fallback palette (default Windows blue).
    pub const DEFAULT: Self = Self {
        light3: rgba(0x99EBFF, 1.0),
        light2: rgba(0x60CDFF, 1.0),
        light1: rgba(0x0093F9, 1.0),
        base: rgba(0x0078D4, 1.0),
        dark1: rgba(0x005FB8, 1.0),
        dark2: rgba(0x004C87, 1.0),
        dark3: rgba(0x003A6B, 1.0),
    };

    /// The palette Explorer stores for the current accent colour. Reading the
    /// registry avoids activating WinRT's UISettings (extra DLLs and RAM).
    pub fn system() -> Self {
        unsafe {
            let mut buf = [0u8; 32];
            let mut size = buf.len() as u32;
            let r = RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
                w!("AccentPalette"),
                RRF_RT_REG_BINARY,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut size),
            );
            if r.is_err() || size < 28 {
                return Self::DEFAULT;
            }
            let c = |i: usize| {
                rgba(
                    ((buf[i * 4] as u32) << 16)
                        | ((buf[i * 4 + 1] as u32) << 8)
                        | buf[i * 4 + 2] as u32,
                    1.0,
                )
            };
            Self {
                light3: c(0),
                light2: c(1),
                light1: c(2),
                base: c(3),
                dark1: c(4),
                dark2: c(5),
                dark3: c(6),
            }
        }
    }
}

/// Semantic colours (WinUI theme resources).
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_tertiary: Color,
    pub text_disabled: Color,
    /// Links and accent-coloured text.
    pub accent_text: Color,
    pub text_on_accent: Color,
    pub text_on_accent_secondary: Color,
    pub control_fill: Color,
    pub control_fill_secondary: Color,
    pub control_fill_tertiary: Color,
    pub control_fill_disabled: Color,
    pub control_fill_input_active: Color,
    pub control_stroke: Color,
    pub control_stroke_secondary: Color,
    pub control_strong_stroke: Color,
    pub subtle_fill_secondary: Color,
    pub subtle_fill_tertiary: Color,
    pub accent_fill: Color,
    pub accent_fill_secondary: Color,
    pub accent_fill_tertiary: Color,
    pub accent_fill_disabled: Color,
    pub card_fill: Color,
    pub card_fill_secondary: Color,
    pub card_stroke: Color,
    pub divider: Color,
    pub surface_stroke: Color,
    /// Tooltips and other small flyouts: solid stand-in for WinUI's in-app
    /// acrylic (its fallback colour) and `SurfaceStrokeColorFlyout`.
    pub flyout_fill: Color,
    pub flyout_stroke: Color,
    pub focus_outer: Color,
    pub focus_inner: Color,
    pub solid_base: Color,
    pub solid_secondary: Color,
    pub solid_tertiary: Color,
    /// Text selection background in text inputs (white text on top).
    pub selection_fill: Color,
    /// Translucent selection highlight for read-only text (text keeps its colour).
    pub selection_highlight: Color,
    /// Background of inline code and code blocks.
    pub code_fill: Color,
    pub code_block_fill: Color,
    pub code_block_stroke: Color,
}

/// Acrylic material parameters.
#[derive(Clone, Copy, Debug)]
pub struct AcrylicTokens {
    /// Tint for DWM's accent-policy acrylic (alpha in `tint_opacity`).
    pub tint: Color,
    pub tint_opacity: f32,
    pub noise_opacity: f32,
    /// Solid colour used when transparency is off.
    pub fallback: Color,
}

/// Values only the screen search overlay uses, kept here so light/dark
/// tuning lives in one place.
#[derive(Clone, Copy, Debug)]
pub struct OverlayTokens {
    /// Dim over the frozen screenshot right after opening.
    pub dim: f32,
    /// Dim outside the selection once something is selected.
    pub dim_outside_selection: f32,
    /// Overall glow strength; light backgrounds need more alpha to read as "glow".
    pub glow_strength: f32,
    pub selection_frame: Color,
}

/// Corner radii (DIPs).
pub mod radius {
    pub const CONTROL: f32 = 4.0;
    pub const OVERLAY: f32 = 8.0;
    /// Matches DWM's `DWMWCP_ROUND`: our drawing must follow DWM's clip.
    pub const WINDOW: f32 = 8.0;
    /// DWM's `DWMWCP_ROUNDSMALL`, which Windows 11 uses for tooltips and menus.
    pub const TOOLTIP: f32 = 4.0;
}

/// Drop shadows of floating surfaces (DIPs).
pub mod elevation {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Elevation {
        /// Gaussian blur sigma; the shadow reaches about three times as far.
        pub blur: f32,
        /// Downward shift: light comes from above.
        pub offset_y: f32,
    }

    pub const TOOLTIP: Elevation = Elevation {
        blur: 4.0,
        offset_y: 2.0,
    };
}

/// Spacing ramp (DIPs).
pub mod space {
    pub const XXS: f32 = 2.0;
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 20.0;
    pub const XXL: f32 = 24.0;
    pub const XXXL: f32 = 32.0;
}

/// Control sizes (DIPs).
pub mod size {
    pub const CONTROL_HEIGHT: f32 = 32.0;
    pub const ICON: f32 = 16.0;
    pub const FOCUS_STROKE: f32 = 2.0;
}

/// Colours of the glow effects, taken from the brand flame (`brand`), so the
/// overlay edge and the busy ring carry our own look.
pub const GLOW_COLORS: [Color; 4] = [
    rgba(0x2F8CF5, 1.0), // flame blue
    rgba(0x46BEFF, 1.0), // light blue
    rgba(0xFFC24D, 1.0), // amber core
    rgba(0x1D4FD6, 1.0), // deep blue
];

/// Everything needed to draw in one theme.
#[derive(Clone, Debug)]
pub struct Theme {
    pub mode: Mode,
    pub accent: AccentPalette,
    pub c: Colors,
    pub acrylic: AcrylicTokens,
    pub overlay: OverlayTokens,
    pub glow: [Color; 4],
    /// Colour of drop shadows under floating surfaces.
    pub shadow: Color,
}

impl Theme {
    /// Theme following the system (light/dark and accent colour).
    pub fn system() -> Self {
        Self::new(system_mode(), AccentPalette::system())
    }

    pub fn new(mode: Mode, accent: AccentPalette) -> Self {
        let dark = mode == Mode::Dark;
        let c = if dark {
            let a = accent.light2;
            Colors {
                text_primary: rgba(0xFFFFFF, 1.0),
                text_secondary: rgba(0xFFFFFF, 0.786),
                text_tertiary: rgba(0xFFFFFF, 0.545),
                text_disabled: rgba(0xFFFFFF, 0.363),
                accent_text: accent.light3,
                text_on_accent: rgba(0x000000, 1.0),
                text_on_accent_secondary: rgba(0x000000, 0.5),
                control_fill: rgba(0xFFFFFF, 0.061),
                control_fill_secondary: rgba(0xFFFFFF, 0.084),
                control_fill_tertiary: rgba(0xFFFFFF, 0.033),
                control_fill_disabled: rgba(0xFFFFFF, 0.042),
                control_fill_input_active: rgba(0x1E1E1E, 0.7),
                control_stroke: rgba(0xFFFFFF, 0.07),
                control_stroke_secondary: rgba(0xFFFFFF, 0.094),
                control_strong_stroke: rgba(0xFFFFFF, 0.545),
                subtle_fill_secondary: rgba(0xFFFFFF, 0.061),
                subtle_fill_tertiary: rgba(0xFFFFFF, 0.042),
                accent_fill: a,
                accent_fill_secondary: with_alpha(a, 0.9),
                accent_fill_tertiary: with_alpha(a, 0.8),
                accent_fill_disabled: rgba(0xFFFFFF, 0.158),
                card_fill: rgba(0xFFFFFF, 0.051),
                card_fill_secondary: rgba(0xFFFFFF, 0.032),
                card_stroke: rgba(0x000000, 0.1),
                divider: rgba(0xFFFFFF, 0.084),
                surface_stroke: rgba(0x757575, 0.4),
                flyout_fill: rgba(0x2C2C2C, 1.0),
                flyout_stroke: rgba(0x000000, 0.2),
                focus_outer: rgba(0xFFFFFF, 1.0),
                focus_inner: rgba(0x000000, 0.7),
                solid_base: rgba(0x202020, 1.0),
                solid_secondary: rgba(0x1C1C1C, 1.0),
                solid_tertiary: rgba(0x282828, 1.0),
                selection_fill: accent.base,
                selection_highlight: with_alpha(accent.light1, 0.42),
                code_fill: rgba(0xFFFFFF, 0.085),
                code_block_fill: rgba(0x000000, 0.22),
                code_block_stroke: rgba(0xFFFFFF, 0.07),
            }
        } else {
            let a = accent.dark1;
            Colors {
                text_primary: rgba(0x000000, 0.894),
                text_secondary: rgba(0x000000, 0.62),
                text_tertiary: rgba(0x000000, 0.447),
                text_disabled: rgba(0x000000, 0.361),
                accent_text: accent.dark2,
                text_on_accent: rgba(0xFFFFFF, 1.0),
                text_on_accent_secondary: rgba(0xFFFFFF, 0.7),
                control_fill: rgba(0xFFFFFF, 0.7),
                control_fill_secondary: rgba(0xF9F9F9, 0.5),
                control_fill_tertiary: rgba(0xF9F9F9, 0.3),
                control_fill_disabled: rgba(0xF9F9F9, 0.3),
                control_fill_input_active: rgba(0xFFFFFF, 1.0),
                control_stroke: rgba(0x000000, 0.058),
                control_stroke_secondary: rgba(0x000000, 0.162),
                control_strong_stroke: rgba(0x000000, 0.447),
                subtle_fill_secondary: rgba(0x000000, 0.037),
                subtle_fill_tertiary: rgba(0x000000, 0.024),
                accent_fill: a,
                accent_fill_secondary: with_alpha(a, 0.9),
                accent_fill_tertiary: with_alpha(a, 0.8),
                accent_fill_disabled: rgba(0x000000, 0.217),
                card_fill: rgba(0xFFFFFF, 0.7),
                card_fill_secondary: rgba(0xF6F6F6, 0.5),
                card_stroke: rgba(0x000000, 0.058),
                divider: rgba(0x000000, 0.08),
                surface_stroke: rgba(0x000000, 0.058),
                flyout_fill: rgba(0xF9F9F9, 1.0),
                flyout_stroke: rgba(0x000000, 0.058),
                focus_outer: rgba(0x000000, 0.894),
                focus_inner: rgba(0xFFFFFF, 0.7),
                solid_base: rgba(0xF3F3F3, 1.0),
                solid_secondary: rgba(0xEEEEEE, 1.0),
                solid_tertiary: rgba(0xF9F9F9, 1.0),
                selection_fill: accent.base,
                selection_highlight: with_alpha(accent.light1, 0.3),
                code_fill: rgba(0x000000, 0.06),
                code_block_fill: rgba(0xFFFFFF, 0.55),
                code_block_stroke: rgba(0x000000, 0.07),
            }
        };
        let acrylic = if dark {
            AcrylicTokens {
                tint: rgba(0x2C2C2C, 1.0),
                tint_opacity: 0.80,
                noise_opacity: 0.035,
                fallback: rgba(0x2C2C2C, 1.0),
            }
        } else {
            AcrylicTokens {
                tint: rgba(0xFCFCFC, 1.0),
                tint_opacity: 0.80,
                noise_opacity: 0.025,
                fallback: rgba(0xF9F9F9, 1.0),
            }
        };
        let overlay = if dark {
            OverlayTokens {
                dim: 0.30,
                dim_outside_selection: 0.58,
                glow_strength: 1.0,
                selection_frame: rgba(0xFFFFFF, 1.0),
            }
        } else {
            OverlayTokens {
                dim: 0.22,
                dim_outside_selection: 0.45,
                glow_strength: 1.15,
                selection_frame: rgba(0xFFFFFF, 1.0),
            }
        };
        Self {
            mode,
            accent,
            c,
            acrylic,
            overlay,
            glow: GLOW_COLORS,
            shadow: if dark {
                rgba(0x000000, 0.5)
            } else {
                rgba(0x000000, 0.22)
            },
        }
    }

    pub fn is_dark(&self) -> bool {
        self.mode == Mode::Dark
    }

    pub fn with_glow(mut self, glow: [Color; 4]) -> Self {
        self.glow = glow;
        self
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_parsing() {
        let c = parse_hex("#FF8000").unwrap();
        assert_eq!((c.r, c.g, c.b), (1.0, 128.0 / 255.0, 0.0));
        assert!(parse_hex("12345").is_none());
    }

    #[test]
    fn themes_differ_in_text_colour() {
        let d = Theme::new(Mode::Dark, AccentPalette::DEFAULT);
        let l = Theme::new(Mode::Light, AccentPalette::DEFAULT);
        assert!(d.c.text_primary.r > 0.9 && l.c.text_primary.r < 0.1);
    }
}
