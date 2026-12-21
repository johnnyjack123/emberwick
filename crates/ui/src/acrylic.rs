//! Backdrop materials: DWM window attributes, the system acrylic paths and a
//! self-drawn acrylic for surfaces inside our own content (overlay bars).
//!
//! Two ways to get real acrylic behind a window (see spikes/overlay-ui/RESULTS.md):
//! - [`accent_acrylic`]: undocumented `SetWindowCompositionAttribute`
//!   accent policy. Works while the window is inactive (no-activate pill).
//! - [`Backdrop::Transient`]: documented `DWMWA_SYSTEMBACKDROP_TYPE`, but DWM
//!   shows a flat fallback colour while the window is not active.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COMPOSITE_MODE_SOURCE_OVER};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Controls::MARGINS;
use windows::core::{BOOL, Result, s, w};
use windows_numerics::Matrix3x2;

use crate::gfx::{Gfx, Rect, inflate, rect, rrect};
use crate::theme::{Theme, fade, with_alpha};

pub fn set_dwm<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, v: T) -> Result<()> {
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attr,
            &v as *const T as *const _,
            std::mem::size_of::<T>() as u32,
        )
    }
}

/// What DWM draws behind the window's (transparent) DComp content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    /// Nothing: fully transparent where our content is transparent.
    None,
    /// Accent-policy acrylic (works without activation). Default for the pill.
    AccentAcrylic,
    /// `DWMSBT_TRANSIENTWINDOW`: documented acrylic, flat while inactive.
    Transient,
    /// `DWMSBT_MAINWINDOW`: Mica.
    Mica,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corners {
    Default,
    Square,
    /// 8 DIP, DWM's standard window radius.
    Round,
    /// 4 DIP.
    RoundSmall,
}

/// Applies corner style, dark frame, backdrop and "no transition" to a popup.
/// The backdrop only covers the "frame", so the frame is extended over the
/// whole client area (sheet of glass).
pub fn style_window(hwnd: HWND, theme: &Theme, backdrop: Backdrop, corners: Corners) -> Result<()> {
    unsafe {
        set_dwm(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            BOOL(theme.is_dark() as i32),
        )?;
        let pref = match corners {
            Corners::Default => DWMWCP_DEFAULT,
            Corners::Square => DWMWCP_DONOTROUND,
            Corners::Round => DWMWCP_ROUND,
            Corners::RoundSmall => DWMWCP_ROUNDSMALL,
        };
        set_dwm(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, pref)?;
        // DWM's default open/close animations would fight our own.
        set_dwm(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, BOOL(1))?;
        let sbt = match backdrop {
            Backdrop::None | Backdrop::AccentAcrylic => DWMSBT_NONE,
            Backdrop::Transient => DWMSBT_TRANSIENTWINDOW,
            Backdrop::Mica => DWMSBT_MAINWINDOW,
        };
        set_dwm(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, sbt)?;
        if backdrop != Backdrop::None {
            DwmExtendFrameIntoClientArea(
                hwnd,
                &MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                },
            )?;
        }
        if backdrop == Backdrop::AccentAcrylic {
            let t = theme.acrylic.tint;
            let rgb =
                ((t.r * 255.0) as u32) << 16 | ((t.g * 255.0) as u32) << 8 | (t.b * 255.0) as u32;
            // 0x99 measured to match the Fluent acrylic look on top of DWM's own luminosity layer.
            accent_acrylic(hwnd, rgb, 0x99)?;
        }
        Ok(())
    }
}

/// Undocumented `SetWindowCompositionAttribute(WCA_ACCENT_POLICY)` with
/// ACCENT_ENABLE_ACRYLICBLURBEHIND. Unlike DWMWA_SYSTEMBACKDROP_TYPE it does
/// not fall back to a flat colour while the window is inactive, which is the
/// normal state of a no-activate pill. Used by many shell tools since
/// Windows 10 1803; resolved at runtime so a missing export is just an error.
pub fn accent_acrylic(hwnd: HWND, tint_rgb: u32, alpha: u8) -> Result<()> {
    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient_abgr: u32,
        animation_id: u32,
    }
    #[repr(C)]
    struct WinCompAttrData {
        attrib: u32,
        data: *mut core::ffi::c_void,
        size: usize,
    }
    type SetWca = unsafe extern "system" fn(HWND, *mut WinCompAttrData) -> BOOL;
    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
    unsafe {
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let user32 = GetModuleHandleW(w!("user32.dll"))?;
        let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else {
            return Err(windows::core::Error::from_thread());
        };
        let f: SetWca = std::mem::transmute(f);
        let (r, g, b) = (
            (tint_rgb >> 16) & 0xFF,
            (tint_rgb >> 8) & 0xFF,
            tint_rgb & 0xFF,
        );
        let mut policy = AccentPolicy {
            state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
            flags: 0,
            gradient_abgr: (alpha as u32) << 24 | b << 16 | g << 8 | r,
            animation_id: 0,
        };
        let mut data = WinCompAttrData {
            attrib: WCA_ACCENT_POLICY,
            data: &mut policy as *mut _ as *mut _,
            size: size_of::<AccentPolicy>(),
        };
        f(hwnd, &mut data).ok()
    }
}

/// Self-drawn acrylic: a pre-blurred copy of what is behind + tint + noise +
/// hairline. Used inside full-screen content (the overlay's action bar) where
/// DWM cannot help. The backdrop is blurred once at 1/8 resolution: blurring
/// the full 5 MP frame through the effect graph every frame cost ~100 MB of
/// D2D intermediates and several ms per frame (spike measurement).
pub struct AcrylicSurface {
    backdrop: ID2D1Bitmap1,
    noise: ID2D1BitmapBrush1,
}

impl AcrylicSurface {
    /// `source` covers `source_dip` (DIPs, usually the whole screen).
    pub fn new(
        gfx: &Gfx,
        source: &ID2D1Bitmap1,
        source_dip: Rect,
        dpi: f32,
        sigma_dip: f32,
    ) -> Result<Self> {
        const F: f32 = 0.125;
        let px = unsafe { source.GetPixelSize() };
        let (bw, bh) = (
            (px.width as f32 * F).ceil() as u32,
            (px.height as f32 * F).ceil() as u32,
        );
        let small_dpi = dpi * F;
        let small = gfx.create_target_bitmap(bw, bh, small_dpi)?;
        let blurred = gfx.create_target_bitmap(bw, bh, small_dpi)?;
        unsafe {
            let dc = &gfx.dc;
            let old = dc.GetTarget().ok();
            let (mut ox, mut oy) = (0.0, 0.0);
            dc.GetDpi(&mut ox, &mut oy);
            let old_tf = crate::gfx::get_transform(dc);
            dc.SetTransform(&Matrix3x2::identity());
            dc.SetTarget(&small);
            dc.SetDpi(small_dpi, small_dpi);
            let w = source_dip.right - source_dip.left;
            let h = source_dip.bottom - source_dip.top;
            dc.DrawBitmap(
                source,
                Some(&rect(0.0, 0.0, w, h)),
                1.0,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            );
            let blur = gfx.gaussian_blur(sigma_dip, true)?;
            blur.SetInput(0, &small, true);
            dc.SetTarget(&blurred);
            dc.Clear(Some(&crate::theme::rgba(0, 0.0)));
            dc.DrawImage(
                &blur.GetOutput()?,
                None,
                None,
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            if let Some(t) = &old {
                dc.SetTarget(t);
            }
            dc.SetDpi(ox, oy);
            dc.SetTransform(&old_tf);
        }
        Ok(Self {
            backdrop: blurred,
            noise: gfx.noise_brush(dpi)?,
        })
    }

    /// Starts an acrylic surface at `r` (DIPs, same space as the source);
    /// content drawn until [`AcrylicSurface::end`] is clipped to it.
    pub fn begin(
        &self,
        gfx: &Gfx,
        theme: &Theme,
        r: D2D_RECT_F,
        radius: f32,
        opacity: f32,
    ) -> Result<()> {
        gfx.push_rounded_layer(r, radius, opacity)?;
        unsafe {
            let dc = &gfx.dc;
            dc.DrawBitmap(
                &self.backdrop,
                Some(&r),
                1.0,
                D2D1_INTERPOLATION_MODE_LINEAR,
                Some(&r),
                None,
            );
            if crate::theme::transparency_enabled() {
                dc.FillRectangle(
                    &r,
                    gfx.solid(with_alpha(theme.acrylic.tint, theme.acrylic.tint_opacity)),
                );
            } else {
                dc.FillRectangle(&r, gfx.solid(theme.acrylic.fallback));
            }
            self.noise.SetOpacity(theme.acrylic.noise_opacity);
            dc.FillRectangle(&r, &self.noise);
        }
        Ok(())
    }

    pub fn end(&self, gfx: &Gfx, theme: &Theme, r: D2D_RECT_F, radius: f32, opacity: f32) {
        gfx.pop_layer();
        unsafe {
            gfx.dc.DrawRoundedRectangle(
                &rrect(inflate(r, -0.5), radius - 0.5),
                gfx.solid(fade(theme.c.surface_stroke, opacity)),
                1.0,
                None,
            );
        }
    }
}
