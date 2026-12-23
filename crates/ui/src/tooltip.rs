//! Tooltips: a short help text for a control that appears once the pointer
//! rests on it or keyboard focus lands on it, like WinUI's `ToolTip`.
//!
//! - [`TooltipState`] decides *when* one shows (delays, dismissal). The
//!   [`Router`](crate::widget::Router) feeds it; widgets supply the text
//!   through [`Widget::tooltip`](crate::widget::Widget::tooltip).
//! - [`Bubble`] draws one, for the live popup and offscreen snapshots alike.
//! - [`TooltipPopup`] is the window the [`Host`](crate::host::Host) shows it in.
//!
//! Why a popup window of its own: the pill is a 56 DIP high window right
//! above the taskbar with DWM acrylic edge to edge, so a tooltip above its
//! buttons lies outside the window. The popup is created on first use, holds
//! one small DirectComposition surface and is only redrawn when its text
//! changes (0.3 to 0.8 MB private in `widgets_demo`); DWM runs the fades, so
//! the scene's window renders no extra frames for them. The comctl32 tooltip control would have needed
//! comctl32 v6 and uxtheme loaded, tool rectangles kept in sync with our
//! hand-drawn controls, and an undocumented visual style name for dark mode,
//! and it draws with the GDI message font instead of Segoe UI Variable.

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_NONE, ID2D1Image,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual3,
};
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat, IDWriteTextLayout};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Interface, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::acrylic::set_dwm;
use crate::anim::{animations_enabled, duration};
use crate::gfx::{Gfx, Rect, RectExt, rect, snap, v2, xywh};
use crate::text::{self, ramp};
use crate::theme::{Theme, elevation, radius};
use crate::widget::WidgetId;
use crate::window;

/// WinUI's `ToolTipMaxWidth`; longer texts wrap.
pub const MAX_WIDTH: f32 = 320.0;
/// WinUI's `ToolTipBorderThemePadding` (left, top, right, bottom), which
/// includes the 1 DIP border.
const PAD: (f32, f32, f32, f32) = (9.0, 6.0, 9.0, 8.0);
/// Space between the control and the tooltip.
pub const GAP: f32 = 6.0;
/// Room around the bubble for its shadow.
pub const MARGIN: f32 = elevation::TOOLTIP.blur * 3.0 + elevation::TOOLTIP.offset_y;

/// Delays in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    /// Resting time before a tooltip appears.
    pub initial: f64,
    /// Moving on from one tooltip to the next control.
    pub reshow: f64,
    /// A tooltip closes by itself after this long.
    pub autopop: f64,
}

impl Timing {
    pub const DEFAULT: Self = Self {
        initial: 0.5,
        reshow: 0.1,
        autopop: 5.0,
    };

    /// Derived from the double-click time the way comctl32 does it, so the
    /// user's setting applies (500 ms, 100 ms and 5 s by default).
    pub fn system() -> Self {
        let d = unsafe { GetDoubleClickTime() } as f64 / 1000.0;
        if d > 0.0 {
            Self {
                initial: d,
                reshow: d / 5.0,
                autopop: d * 10.0,
            }
        } else {
            Self::DEFAULT
        }
    }
}

/// What made a control the tooltip's target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Pointer,
    Focus,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    id: WidgetId,
    source: Source,
    due: f64,
}

/// When which control's tooltip is visible. Pure state, driven by the
/// router's input handling and polled once per frame.
#[derive(Debug, Default)]
pub struct TooltipState {
    timing: Option<Timing>,
    target: Option<Target>,
    shown_at: Option<f64>,
    /// Closed by a click, a key or the time limit: stays closed until the
    /// target changes, so it does not pop up again under a resting pointer.
    dismissed: bool,
    /// When the last tooltip closed because the target changed; the next one
    /// soon after appears after the short reshow delay.
    closed_at: Option<f64>,
}

impl TooltipState {
    pub fn with_timing(timing: Timing) -> Self {
        Self {
            timing: Some(timing),
            ..Self::default()
        }
    }

    fn timing(&mut self) -> Timing {
        *self.timing.get_or_insert_with(Timing::system)
    }

    /// The pointer or the keyboard focus moved to `id` (`None`: to nothing
    /// that has a tooltip).
    pub fn retarget(&mut self, id: Option<WidgetId>, source: Source, now: f64) {
        if self.target.map(|t| t.id) == id {
            return;
        }
        let t = self.timing();
        let warm = self.shown_at.is_some() || self.closed_at.is_some_and(|c| now - c <= t.initial);
        self.close(now);
        self.dismissed = false;
        self.target = id.map(|id| Target {
            id,
            source,
            due: now + if warm { t.reshow } else { t.initial },
        });
    }

    fn close(&mut self, now: f64) {
        if self.shown_at.take().is_some() {
            self.closed_at = Some(now);
        }
    }

    /// A click, a key press or scrolling: close, and stay closed until the
    /// target changes.
    pub fn dismiss(&mut self) {
        self.shown_at = None;
        self.closed_at = None;
        self.dismissed = true;
    }

    /// The pointer left the window, or focus moved without the keyboard:
    /// forget a target that came from `source`.
    pub fn leave(&mut self, source: Source, now: f64) {
        if self.target.is_some_and(|t| t.source == source) {
            self.close(now);
            self.target = None;
            self.dismissed = false;
        }
    }

    /// The control whose tooltip is visible at `now`, and when that changes
    /// next (to schedule a frame).
    pub fn poll(&mut self, now: f64) -> (Option<WidgetId>, Option<f64>) {
        let Some(target) = self.target else {
            return (None, None);
        };
        if self.dismissed {
            return (None, None);
        }
        if now < target.due {
            return (None, Some(target.due));
        }
        let autopop = self.timing().autopop;
        let end = *self.shown_at.get_or_insert(now) + autopop;
        if now >= end {
            self.dismiss();
            return (None, None);
        }
        (Some(target.id), Some(end))
    }
}

/// A tooltip to show: the scene publishes it in [`crate::widget::CxOut`]
/// and the host displays it.
#[derive(Clone, Debug, PartialEq)]
pub struct Tooltip {
    pub id: WidgetId,
    pub text: String,
    /// The control's bounds in client DIPs; the tooltip is centred on it.
    pub anchor: Rect,
}

/// Where a bubble of `size` goes for a control at `anchor` in `window`:
/// centred above it, below it when there is no room above, and moved into
/// `area`. It never straddles the window's edge: a bubble that would cross
/// it moves out to `gap` beyond (above a toolbar-like window such as the
/// pill). All in the same units (DIPs on a snapshot canvas, screen pixels).
pub fn place(anchor: Rect, size: (f32, f32), area: Rect, window: Rect, gap: f32) -> Rect {
    let (w, h) = size;
    let centre = (anchor.left + anchor.right) / 2.0;
    let x = (centre - w / 2.0).min(area.right - w).max(area.left);
    let mut above = anchor.top - gap - h;
    if above < window.top + gap && above + h > window.top - gap {
        above = window.top - gap - h;
    }
    let y = if above >= area.top {
        above
    } else {
        let mut below = anchor.bottom + gap;
        if below < window.bottom + gap && below + h > window.bottom - gap {
            below = window.bottom + gap;
        }
        below.min(area.bottom - h)
    };
    xywh(x, y, w, h)
}

/// The text format of tooltips: Fluent's caption style, wrapping.
pub fn text_format(gfx: &Gfx) -> Result<IDWriteTextFormat> {
    text::format_style(gfx, &ramp::CAPTION, true)
}

/// A laid-out tooltip.
pub struct Bubble {
    layout: IDWriteTextLayout,
    /// Outer size in DIPs, border included.
    pub width: f32,
    pub height: f32,
}

impl Bubble {
    pub fn new(gfx: &Gfx, format: &IDWriteTextFormat, s: &str) -> Result<Self> {
        let wide = text::wide(s);
        let max_text = MAX_WIDTH - PAD.0 - PAD.2;
        let layout = unsafe {
            gfx.dwrite
                .CreateTextLayout(&wide, format, max_text, 10_000.0)?
        };
        let m = text::metrics(&layout);
        Ok(Self {
            layout,
            width: (m.width.ceil() + PAD.0 + PAD.2).min(MAX_WIDTH),
            height: m.height.ceil() + PAD.1 + PAD.3,
        })
    }

    pub fn size(&self) -> (f32, f32) {
        (self.width, self.height)
    }

    /// Draws the bubble with its shadow, top-left corner at `at` (DIPs).
    pub fn draw(&self, gfx: &Gfx, theme: &Theme, at: Vector2, scale: f32) {
        let r = xywh(at.x, at.y, self.width, self.height);
        let e = elevation::TOOLTIP;
        gfx.ring_shadow(
            r.offset(0.0, e.offset_y),
            radius::TOOLTIP,
            e.blur,
            theme.shadow,
        );
        gfx.fill_rrect(r, radius::TOOLTIP, theme.c.flyout_fill);
        gfx.stroke_rrect(r, radius::TOOLTIP, theme.c.flyout_stroke, 1.0);
        let origin = v2(snap(at.x + PAD.0, scale), snap(at.y + PAD.1, scale));
        unsafe {
            gfx.dc.DrawTextLayout(
                origin,
                &self.layout,
                gfx.solid(theme.c.text_primary),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }
}

/// What the popup currently shows.
#[derive(Clone, Debug, PartialEq)]
struct Content {
    text: String,
    dark: bool,
    dpi: u32,
}

/// The always-on-top window a [`Tooltip`] appears in, owned by the scene's
/// window so it shares its lifetime and stays above it. It never activates
/// and lets clicks through.
pub struct TooltipPopup {
    hwnd: HWND,
    owner: HWND,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual3,
    surface: Option<(IDCompositionSurface, u32, u32)>,
    format: IDWriteTextFormat,
    content: Option<Content>,
    /// Bubble size (DIPs) of `content`.
    bubble: (f32, f32),
    rect: RECT,
    visible: bool,
    /// Fading out: hide the window at this time.
    hide_at: Option<f64>,
}

const CLASS: windows::core::PCWSTR = w!("CtsTooltip");
/// Surface sizes are rounded up to this many pixels.
const SURFACE_STEP: u32 = 64;

impl TooltipPopup {
    pub fn new(gfx: &Gfx, owner: HWND, exclude_from_capture: bool) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(popup_proc),
                hInstance: instance.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            // Fails harmlessly when a second host registers it again.
            RegisterClassExW(&wc);
            // Layered + transparent: clicks fall through to whatever is below.
            let ex = WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TRANSPARENT
                | WS_EX_LAYERED
                | WS_EX_NOREDIRECTIONBITMAP;
            let hwnd = CreateWindowExW(
                ex,
                CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                Some(instance.into()),
                None,
            )?;
            // A layered window stays invisible until it has an alpha.
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            let _ = set_dwm(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, BOOL(1));
            let _ = set_dwm(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND);
            if exclude_from_capture
                && let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)
            {
                eprintln!("tooltip: display affinity failed: {e}");
            }
            let target = gfx.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gfx.dcomp.CreateVisual()?;
            target.SetRoot(&visual)?;
            Ok(Self {
                hwnd,
                owner,
                _target: target,
                visual: visual.cast()?,
                surface: None,
                format: text_format(gfx)?,
                content: None,
                bubble: (0.0, 0.0),
                rect: RECT::default(),
                visible: false,
                hide_at: None,
            })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Visible or fading out.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// When a fade-out ends and the window must be hidden.
    pub fn hide_at(&self) -> Option<f64> {
        self.hide_at
    }

    /// Shows `tip` for a control of the owner window, whose screen rectangle
    /// is `owner_rect` (pixels). Cheap when nothing changed.
    pub fn show(
        &mut self,
        gfx: &Gfx,
        theme: &Theme,
        tip: &Tooltip,
        owner_rect: RECT,
        dpi: f32,
    ) -> Result<()> {
        let s = dpi / 96.0;
        let content = Content {
            text: tip.text.clone(),
            dark: theme.is_dark(),
            dpi: dpi.round() as u32,
        };
        let changed = self.content.as_ref() != Some(&content);
        let bubble = if changed {
            Some(Bubble::new(gfx, &self.format, &tip.text)?)
        } else {
            None
        };
        if let Some(b) = &bubble {
            self.bubble = b.size();
        }
        // Whole pixels, so the bubble's edges stay crisp.
        let (bw, bh) = ((self.bubble.0 * s).ceil(), (self.bubble.1 * s).ceil());
        let m = (MARGIN * s).ceil() as i32;
        let anchor = rect(
            owner_rect.left as f32 + tip.anchor.left * s,
            owner_rect.top as f32 + tip.anchor.top * s,
            owner_rect.left as f32 + tip.anchor.right * s,
            owner_rect.top as f32 + tip.anchor.bottom * s,
        );
        let work = window::monitor_of_window(self.owner).work;
        let area = rect(
            work.left as f32,
            work.top as f32,
            work.right as f32,
            work.bottom as f32,
        );
        let window = rect(
            owner_rect.left as f32,
            owner_rect.top as f32,
            owner_rect.right as f32,
            owner_rect.bottom as f32,
        );
        let b = place(anchor, (bw, bh), area, window, (GAP * s).round());
        let (bl, bt) = (b.left.round() as i32, b.top.round() as i32);
        let win = RECT {
            left: bl - m,
            top: bt - m,
            right: bl + bw as i32 + m,
            bottom: bt + bh as i32 + m,
        };
        let fully_shown = self.visible && self.hide_at.is_none();
        if fully_shown && !changed && win == self.rect {
            return Ok(());
        }
        let (pw, ph) = ((win.right - win.left) as u32, (win.bottom - win.top) as u32);
        if let Some(bubble) = &bubble {
            self.draw(gfx, theme, bubble, pw, ph, dpi, m as f32 / s)?;
            self.content = Some(content);
        }
        unsafe {
            if fully_shown {
                self.visual.SetOpacity2(1.0)?;
            } else {
                self.fade(gfx, 0.0, 1.0, duration::NORMAL)?;
            }
            gfx.dcomp.Commit()?;
            // Content first, then the window, so it never shows up empty.
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                win.left,
                win.top,
                pw as i32,
                ph as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOREDRAW,
            )?;
        }
        self.rect = win;
        self.visible = true;
        self.hide_at = None;
        Ok(())
    }

    /// Fades out; [`Self::tick`] hides the window afterwards.
    pub fn hide(&mut self, gfx: &Gfx, now: f64) -> Result<()> {
        if !self.visible || self.hide_at.is_some() {
            return Ok(());
        }
        if animations_enabled() {
            self.fade(gfx, 1.0, 0.0, duration::FAST)?;
            unsafe { gfx.dcomp.Commit()? };
            self.hide_at = Some(now + duration::FAST);
        } else {
            self.hide_now();
        }
        Ok(())
    }

    /// Call every loop iteration: finishes a fade-out.
    pub fn tick(&mut self, now: f64) {
        if self.hide_at.is_some_and(|t| now >= t) {
            self.hide_now();
        }
    }

    fn hide_now(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.visible = false;
        self.hide_at = None;
    }

    /// Opacity from `from` to `to`, run by DWM: decelerating in, accelerating out.
    fn fade(&self, gfx: &Gfx, from: f32, to: f32, dur: f64) -> Result<()> {
        if !animations_enabled() {
            return unsafe { self.visual.SetOpacity2(to) };
        }
        unsafe {
            let a = gfx.dcomp.CreateAnimation()?;
            let d = dur as f32;
            let k = to - from;
            if to > from {
                // 1 - (1 - x)^3 = 3x - 3x² + x³
                a.AddCubic(0.0, from, 3.0 * k / d, -3.0 * k / (d * d), k / (d * d * d))?;
            } else {
                // x²
                a.AddCubic(0.0, from, 0.0, k / (d * d), 0.0)?;
            }
            a.End(dur, to)?;
            self.visual.SetOpacity(&a)
        }
    }

    /// Renders the bubble for a window of `pw` x `ph` pixels, at `inset` DIPs
    /// from the corner. The surface only grows, in steps, so tooltips of
    /// similar size share one; the window clips what it does not use.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        gfx: &Gfx,
        theme: &Theme,
        bubble: &Bubble,
        pw: u32,
        ph: u32,
        dpi: f32,
        inset: f32,
    ) -> Result<()> {
        let scale = dpi / 96.0;
        unsafe {
            if self
                .surface
                .as_ref()
                .is_none_or(|(_, w, h)| *w < pw || *h < ph)
            {
                let (sw, sh) = (
                    pw.div_ceil(SURFACE_STEP) * SURFACE_STEP,
                    ph.div_ceil(SURFACE_STEP) * SURFACE_STEP,
                );
                let surface = gfx.dcomp.CreateSurface(
                    sw,
                    sh,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?;
                self.visual.SetContent(&surface)?;
                self.surface = Some((surface, sw, sh));
            }
            let Some((surface, sw, sh)) = &self.surface else {
                return Ok(());
            };
            let mut offset = POINT::default();
            let dxgi: IDXGISurface = surface.BeginDraw(None, &mut offset)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let drawn = (|| -> Result<()> {
                let target = gfx.dc.CreateBitmapFromDxgiSurface(&dxgi, Some(&props))?;
                let dc = &gfx.dc;
                dc.SetTarget(&target);
                dc.SetDpi(dpi, dpi);
                dc.BeginDraw();
                // The surface may be a region of a larger atlas.
                dc.SetTransform(&Matrix3x2::translation(
                    offset.x as f32 / scale,
                    offset.y as f32 / scale,
                ));
                let (w, h) = (*sw as f32 / scale, *sh as f32 / scale);
                dc.PushAxisAlignedClip(&rect(0.0, 0.0, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
                dc.Clear(Some(&crate::theme::rgba(0, 0.0)));
                bubble.draw(gfx, theme, v2(inset, inset), scale);
                dc.PopAxisAlignedClip();
                dc.SetTransform(&Matrix3x2::identity());
                let ended = dc.EndDraw(None, None);
                dc.SetTarget(None::<&ID2D1Image>);
                ended
            })();
            // EndDraw on the surface even after a failed draw, or the
            // surface stays locked.
            surface.EndDraw()?;
            drawn
        }
    }
}

impl Drop for TooltipPopup {
    fn drop(&mut self) {
        unsafe {
            // Already gone when the owner was destroyed first.
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                // See window.rs: layered windows repeat WM_PAINT forever unless
                // it is acknowledged with BeginPaint/EndPaint.
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> Option<WidgetId> {
        Some(WidgetId(n))
    }

    /// Binary fractions, so the sums in the assertions are exact.
    fn state() -> TooltipState {
        TooltipState::with_timing(Timing {
            initial: 0.5,
            reshow: 0.125,
            autopop: 5.0,
        })
    }

    #[test]
    fn appears_after_the_initial_delay() {
        let mut s = state();
        s.retarget(id(1), Source::Pointer, 1.0);
        assert_eq!(s.poll(1.2), (None, Some(1.5)));
        assert_eq!(s.poll(1.5), (id(1), Some(6.5)));
    }

    #[test]
    fn moving_on_from_a_visible_tooltip_is_quick() {
        let mut s = state();
        s.retarget(id(1), Source::Pointer, 0.0);
        assert!(s.poll(0.6).0.is_some());
        s.retarget(id(2), Source::Pointer, 1.0);
        assert_eq!(s.poll(1.0625), (None, Some(1.125)));
        assert_eq!(s.poll(1.125).0, id(2));
        // A gap over empty space keeps it quick for a moment, not forever.
        s.retarget(None, Source::Pointer, 2.0);
        s.retarget(id(3), Source::Pointer, 2.25);
        assert_eq!(s.poll(2.3), (None, Some(2.375)));
        s.retarget(None, Source::Pointer, 3.0);
        s.retarget(id(4), Source::Pointer, 4.0);
        assert_eq!(s.poll(4.2), (None, Some(4.5)));
    }

    #[test]
    fn a_click_closes_it_until_the_pointer_moves_on() {
        let mut s = state();
        s.retarget(id(1), Source::Pointer, 0.0);
        assert!(s.poll(0.6).0.is_some());
        s.dismiss();
        assert_eq!(s.poll(0.7), (None, None));
        assert_eq!(s.poll(3.0), (None, None));
        s.retarget(id(1), Source::Pointer, 3.0);
        assert_eq!(s.poll(4.0), (None, None));
        s.retarget(id(2), Source::Pointer, 4.0);
        // No reshow shortcut after a dismissal.
        assert_eq!(s.poll(4.2), (None, Some(4.5)));
    }

    #[test]
    fn closes_by_itself_after_a_while() {
        let mut s = state();
        s.retarget(id(1), Source::Focus, 0.0);
        assert_eq!(s.poll(0.5), (id(1), Some(5.5)));
        assert_eq!(s.poll(5.5), (None, None));
        assert_eq!(s.poll(9.0), (None, None));
    }

    #[test]
    fn leaving_only_forgets_targets_of_that_source() {
        let mut s = state();
        s.retarget(id(1), Source::Focus, 0.0);
        s.leave(Source::Pointer, 0.1);
        assert_eq!(s.poll(0.6).0, id(1));
        s.leave(Source::Focus, 0.7);
        assert_eq!(s.poll(0.8), (None, None));
    }

    #[test]
    fn placed_above_and_kept_on_screen() {
        let area = rect(0.0, 0.0, 1000.0, 800.0);
        let b = place(
            rect(100.0, 500.0, 132.0, 532.0),
            (60.0, 30.0),
            area,
            area,
            6.0,
        );
        assert_eq!(
            (b.left, b.top, b.right, b.bottom),
            (86.0, 464.0, 146.0, 494.0)
        );
        // No room above: below the control.
        let b = place(
            rect(100.0, 10.0, 132.0, 42.0),
            (60.0, 30.0),
            area,
            area,
            6.0,
        );
        assert_eq!(b.top, 48.0);
        // At the right edge: pushed left.
        let b = place(
            rect(980.0, 500.0, 1000.0, 520.0),
            (60.0, 30.0),
            area,
            area,
            6.0,
        );
        assert_eq!(b.right, 1000.0);
    }

    #[test]
    fn never_across_the_window_edge() {
        let area = rect(0.0, 0.0, 1000.0, 800.0);
        // A button 12 below the top of a 56 high bar: the bubble goes above the bar.
        let bar = rect(200.0, 700.0, 800.0, 756.0);
        let b = place(
            rect(500.0, 712.0, 532.0, 744.0),
            (60.0, 30.0),
            area,
            bar,
            6.0,
        );
        assert_eq!((b.top, b.bottom), (664.0, 694.0));
        // Deep inside a tall window it stays next to the control.
        let tall = rect(200.0, 200.0, 800.0, 756.0);
        let b = place(
            rect(500.0, 712.0, 532.0, 744.0),
            (60.0, 30.0),
            area,
            tall,
            6.0,
        );
        assert_eq!(b.top, 676.0);
        // Below, out of a window at the top of the screen.
        let top = rect(200.0, 0.0, 800.0, 56.0);
        let b = place(rect(500.0, 12.0, 532.0, 44.0), (60.0, 30.0), area, top, 6.0);
        assert_eq!(b.top, 62.0);
    }
}
