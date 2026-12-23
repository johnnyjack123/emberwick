//! Window host: creates a composition window, converts window messages into
//! DIP [`Input`], and drives a [`Scene`] with a vsync-paced frame loop that
//! sleeps completely while nothing animates. It also shows the tooltip a
//! scene publishes, in a popup window of its own. [`render_offscreen`] runs
//! the same scene against a simulated clock for snapshots.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;
use windows_numerics::Vector2;

use crate::acrylic::{Backdrop, Corners, style_window};
use crate::gfx::{Gfx, Rect, v2};
use crate::metrics::{
    FrameStats, MemInfo, display_refresh_count, mem_info, ms_since_process_start, now_s, refresh_hz,
};
use crate::surface::WindowSurface;
use crate::text::Fonts;
use crate::theme::{Theme, rgba};
use crate::tooltip::{Tooltip, TooltipPopup};
use crate::widget::{Cx, CxOut, DrawCx, Input, PointerButton};
use crate::window::{self, Cursor, WinEvent, WinFlags};

/// A full window's content and behaviour.
pub trait Scene {
    fn input(&mut self, e: &Input, cx: &mut Cx);
    /// Once per frame before drawing.
    fn update(&mut self, cx: &mut Cx);
    fn draw(&mut self, dc: &mut DrawCx) -> Result<()>;
    /// Client size changed (DIPs).
    fn resized(&mut self, _w: f32, _h: f32, _cx: &mut Cx) {}
    /// Opacity and scale DWM applies to the whole content (show/hide
    /// animations without re-rendering).
    fn presence(&self, _now: f64) -> Presence {
        Presence::VISIBLE
    }
    /// WM_CLOSE (Alt+F4, taskbar). Default: close right away.
    fn close_requested(&mut self, cx: &mut Cx) {
        cx.close();
    }
    /// Router focus state for drawing focus rings.
    fn focus_state(&self) -> (Option<crate::widget::WidgetId>, bool) {
        (None, false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Presence {
    pub opacity: f32,
    pub scale: f32,
    /// Scale origin in DIPs.
    pub origin: Vector2,
    pub offset_y: f32,
}

impl Presence {
    pub const VISIBLE: Self = Self {
        opacity: 1.0,
        scale: 1.0,
        origin: Vector2 { x: 0.0, y: 0.0 },
        offset_y: 0.0,
    };
}

/// How the window looks and behaves.
#[derive(Clone, Debug)]
pub struct WindowSpec {
    pub class: String,
    pub title: String,
    /// Window rectangle in physical screen pixels.
    pub rect: RECT,
    pub topmost: bool,
    /// No taskbar button.
    pub tool_window: bool,
    /// Never take focus (demos, passive overlays).
    pub no_activate: bool,
    pub backdrop: Backdrop,
    pub corners: Corners,
    /// Keep the window out of screenshots (and our own captures).
    pub exclude_from_capture: bool,
    /// Which point stays put when the scene asks for a new size.
    pub anchor: Anchor,
}

/// Fixed point of a window that changes size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    TopLeft,
    /// Grows upwards and to both sides (the pill above the taskbar).
    BottomCenter,
}

impl WindowSpec {
    /// A borderless popup above other windows: the pill and the overlay.
    pub fn popup(class: &str, title: &str, rect: RECT) -> Self {
        Self {
            class: class.into(),
            title: title.into(),
            rect,
            topmost: true,
            tool_window: true,
            no_activate: false,
            backdrop: Backdrop::AccentAcrylic,
            corners: Corners::Round,
            exclude_from_capture: true,
            anchor: Anchor::TopLeft,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RunOptions {
    /// Hard stop after this many seconds (demo runs must end on their own).
    pub max_seconds: Option<f64>,
    /// Show without activating (and never steal focus).
    pub no_activate: bool,
    /// Render every vsync even when idle (frame pacing measurements).
    pub continuous: bool,
}

#[derive(Debug, Default)]
pub struct RunReport {
    pub frames: FrameStats,
    pub frame_count: u64,
    /// Process start to the first frame being on screen.
    pub first_frame_ms: f64,
    /// Process start to the first frame being handed to DWM. The gap to
    /// `first_frame_ms` is DWM's: about one refresh normally, far more while
    /// the display is off or the session locked.
    pub first_present_ms: f64,
    pub mem_first_frame: MemInfo,
    pub mem_peak: MemInfo,
    pub mem_end: MemInfo,
    pub refresh_hz: f64,
    /// Display refreshes counted by DWM during the run, and the run's length:
    /// far fewer than `refresh_hz` per second means the display was off or
    /// the session locked, and the frame timings are meaningless.
    pub display_refreshes: Option<u64>,
    pub run_seconds: f64,
}

/// Rapid clicks at one spot count as double/triple clicks.
#[derive(Default)]
struct ClickCounter {
    last_t: f64,
    last_pos: Vector2,
    count: u32,
}

impl ClickCounter {
    fn down(&mut self, now: f64, pos: Vector2) -> u32 {
        let (max_dt, max_d) = unsafe {
            (
                GetDoubleClickTime() as f64 / 1000.0,
                GetSystemMetrics(SM_CXDOUBLECLK) as f32 / 2.0,
            )
        };
        let near = (pos.x - self.last_pos.x).abs() <= max_d.max(4.0)
            && (pos.y - self.last_pos.y).abs() <= max_d.max(4.0);
        self.count = if now - self.last_t <= max_dt && near {
            (self.count % 3) + 1
        } else {
            1
        };
        self.last_t = now;
        self.last_pos = pos;
        self.count
    }
}

/// Converts window messages to DIP input. Shared by live hosts and tests.
pub struct InputTranslator {
    clicks: ClickCounter,
    wheel_lines: u32,
}

impl Default for InputTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl InputTranslator {
    pub fn new() -> Self {
        let mut lines = 3u32;
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                Some(&mut lines as *mut u32 as *mut _),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        Self {
            clicks: ClickCounter::default(),
            wheel_lines: lines.clamp(1, 20),
        }
    }

    pub fn translate(&mut self, e: &WinEvent, scale: f32, now: f64) -> Option<Input> {
        let p = |x: f32, y: f32| v2(x / scale, y / scale);
        Some(match e {
            WinEvent::PointerDown {
                x,
                y,
                pen,
                button,
                mods,
            } => {
                let pos = p(*x, *y);
                let clicks = if *button == PointerButton::Primary {
                    self.clicks.down(now, pos)
                } else {
                    1
                };
                Input::PointerDown {
                    pos,
                    button: *button,
                    clicks,
                    mods: *mods,
                    pen: *pen,
                }
            }
            WinEvent::PointerMove {
                x, y, down, mods, ..
            } => Input::PointerMove {
                pos: p(*x, *y),
                down: *down,
                mods: *mods,
            },
            WinEvent::PointerUp { x, y, mods } => Input::PointerUp {
                pos: p(*x, *y),
                mods: *mods,
            },
            WinEvent::PointerLeave => Input::PointerLeave,
            WinEvent::Wheel {
                x,
                y,
                delta,
                horizontal,
            } => {
                // 16 DIP per line, 3 lines per notch by default: 48 DIP like WinUI.
                let dist = -(*delta as f32) / 120.0 * self.wheel_lines as f32 * 16.0;
                let precise = delta % 120 != 0;
                if *horizontal {
                    Input::Wheel {
                        pos: p(*x, *y),
                        dx: -dist,
                        dy: 0.0,
                        precise,
                    }
                } else {
                    Input::Wheel {
                        pos: p(*x, *y),
                        dx: 0.0,
                        dy: dist,
                        precise,
                    }
                }
            }
            WinEvent::KeyDown { vk, repeat, mods } => Input::KeyDown {
                key: *vk,
                repeat: *repeat,
                mods: *mods,
            },
            WinEvent::KeyUp { vk } => Input::KeyUp { key: *vk },
            WinEvent::Char(c) => Input::Char(*c),
            WinEvent::ImeStart => Input::ImeStart,
            WinEvent::ImeComposition { text, cursor } => Input::ImeComposition {
                text: text.clone(),
                cursor: *cursor,
            },
            WinEvent::ImeCommit(s) => Input::ImeCommit(s.clone()),
            WinEvent::ImeEnd => Input::ImeEnd,
            WinEvent::Focus(f) => Input::WindowFocus(*f),
            WinEvent::DpiChanged { .. }
            | WinEvent::Resized { .. }
            | WinEvent::Close
            | WinEvent::Wake => {
                return None;
            }
        })
    }
}

/// One top-level window with its swap chain.
pub struct Host {
    pub gfx: Gfx,
    pub hwnd: HWND,
    pub surface: WindowSurface,
    pub theme: Theme,
    pub fonts: Fonts,
    pub dpi: f32,
    anchor: Anchor,
    /// Window rectangle (screen pixels). The swap chain may be larger: it
    /// only grows, so animating the window size does not resize buffers
    /// every frame.
    rect: RECT,
    destroyed: bool,
    /// Shared with every [`Waker`]: set while a wake message is in flight, so
    /// a chatty producer (token stream, audio level) posts at most one.
    wake_pending: Arc<AtomicBool>,
    /// Created when the first tooltip shows; most windows never need it.
    tooltip: Option<TooltipPopup>,
    /// Creating the popup failed once: do not retry every frame.
    tooltip_failed: bool,
    exclude_from_capture: bool,
}

/// Lets a worker thread (network, OCR, audio) schedule a frame. The host
/// sleeps completely while idle, so without this the scene would only see
/// new data on the next input event.
#[derive(Clone)]
pub struct Waker {
    // HWND is not Send; the raw handle is only ever passed to PostMessageW,
    // which is safe to call from any thread (and fails harmlessly once the
    // window is gone).
    hwnd: isize,
    pending: Arc<AtomicBool>,
}

impl Waker {
    pub fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(hwnd),
                    window::WM_UI_WAKE,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        }
    }

    /// For APIs that take `Box<dyn Fn() + Send + Sync>` (pilotlight-ocr, pilotlight-net).
    pub fn boxed(&self) -> Box<dyn Fn() + Send + Sync> {
        let w = self.clone();
        Box::new(move || w.wake())
    }

    /// For APIs that take `Arc<dyn Fn() + Send + Sync>` (pilotlight-speech).
    pub fn shared(&self) -> Arc<dyn Fn() + Send + Sync> {
        let w = self.clone();
        Arc::new(move || w.wake())
    }
}

/// Buffers grow in steps of this many DIPs.
const BUFFER_STEP: f32 = 64.0;

impl Host {
    /// Creates the window (hidden) and its swap chain. The window is shown
    /// with the first frame so it never appears empty.
    pub fn new(gfx: &Gfx, spec: &WindowSpec, theme: Theme) -> Result<Self> {
        let mut ex = WS_EX_NOREDIRECTIONBITMAP;
        if spec.topmost {
            ex |= WS_EX_TOPMOST;
        }
        if spec.tool_window {
            ex |= WS_EX_TOOLWINDOW;
        }
        if spec.no_activate {
            ex |= WS_EX_NOACTIVATE;
        }
        let flags = WinFlags {
            no_activate: spec.no_activate,
            ..Default::default()
        };
        let hwnd = window::create_window(&spec.class, &spec.title, ex, WS_POPUP, spec.rect, flags)?;
        style_window(hwnd, &theme, spec.backdrop, spec.corners)?;
        if spec.exclude_from_capture {
            unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)? };
        }
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } as f32;
        let (w, h) = (
            (spec.rect.right - spec.rect.left) as u32,
            (spec.rect.bottom - spec.rect.top) as u32,
        );
        let surface = WindowSurface::new(gfx, hwnd, w, h, dpi, true)?;
        let fonts = Fonts::new(gfx)?;
        Ok(Self {
            gfx: gfx.clone(),
            hwnd,
            surface,
            theme,
            fonts,
            dpi,
            anchor: spec.anchor,
            rect: spec.rect,
            destroyed: false,
            wake_pending: Arc::new(AtomicBool::new(false)),
            tooltip: None,
            tooltip_failed: false,
            exclude_from_capture: spec.exclude_from_capture,
        })
    }

    /// A handle other threads use to request a frame; see [`Waker`].
    pub fn waker(&self) -> Waker {
        Waker {
            hwnd: self.hwnd.0 as isize,
            pending: self.wake_pending.clone(),
        }
    }

    pub fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    /// Client size in DIPs.
    pub fn size_dip(&self) -> (f32, f32) {
        let s = self.scale();
        (
            (self.rect.right - self.rect.left) as f32 / s,
            (self.rect.bottom - self.rect.top) as f32 / s,
        )
    }

    /// Moves/resizes the window (physical pixels) and grows the swap chain if needed.
    pub fn set_rect(&mut self, r: RECT) -> Result<()> {
        self.ensure_buffer((r.right - r.left) as u32, (r.bottom - r.top) as u32)?;
        unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOCOPYBITS,
            )?;
        }
        self.rect = r;
        Ok(())
    }

    fn ensure_buffer(&mut self, w: u32, h: u32) -> Result<()> {
        let step = (BUFFER_STEP * self.scale()) as u32;
        let (bw, bh) = (self.surface.width, self.surface.height);
        if w > bw || h > bh || self.surface.dpi != self.dpi {
            let nw = if w > bw { w.div_ceil(step) * step } else { bw };
            let nh = if h > bh { h.div_ceil(step) * step } else { bh };
            self.surface.resize(&self.gfx, nw, nh, self.dpi)?;
        }
        Ok(())
    }

    /// Window rectangle for a new client size (DIPs) according to the anchor.
    fn rect_for(&self, w: f32, h: f32) -> RECT {
        let s = self.scale();
        let (pw, ph) = ((w * s).round() as i32, (h * s).round() as i32);
        let r = self.rect;
        match self.anchor {
            Anchor::TopLeft => RECT {
                left: r.left,
                top: r.top,
                right: r.left + pw,
                bottom: r.top + ph,
            },
            Anchor::BottomCenter => {
                let cx = (r.left + r.right) / 2;
                RECT {
                    left: cx - pw / 2,
                    top: r.bottom - ph,
                    right: cx - pw / 2 + pw,
                    bottom: r.bottom,
                }
            }
        }
    }

    /// Runs the frame loop until the scene closes the window (or the time limit hits).
    pub fn run(&mut self, scene: &mut dyn Scene, opts: RunOptions) -> Result<RunReport> {
        let mut report = RunReport {
            refresh_hz: refresh_hz(),
            ..Default::default()
        };
        let mut translator = InputTranslator::new();
        let start = now_s();
        let refreshes_at_start = display_refresh_count();
        let mut last_update = start;
        let mut out = CxOut {
            redraw: true,
            ..Default::default()
        };
        let mut frame: u64 = 0;
        let mut last_presence: Option<Presence> = None;
        let mut idle_gap = true;
        let mut cursor = Cursor::Arrow;
        {
            let (w, h) = self.size_dip();
            let mut cx = self.cx(&mut out, start, 0.0);
            scene.resized(w, h, &mut cx);
        }
        let mut pending_rect: Option<RECT> = None;

        loop {
            let now = now_s();
            if let Some(max) = opts.max_seconds
                && now - start > max
                && !self.destroyed
            {
                eprintln!("host: time limit of {max} s reached, closing window");
                unsafe { DestroyWindow(self.hwnd)? };
                self.destroyed = true;
            }
            let want_frame =
                !self.destroyed && (frame == 0 || out.redraw || out.animating || opts.continuous);
            let mut timeout = match out.wake_at {
                Some(t) => ((t - now) * 1000.0).clamp(0.0, 10_000.0) as u32,
                None => INFINITE,
            };
            if opts.max_seconds.is_some() {
                timeout = timeout.min(100);
            }
            if let Some(t) = self.tooltip.as_ref().and_then(TooltipPopup::hide_at) {
                timeout = timeout.min(((t - now) * 1000.0).clamp(0.0, 1000.0).ceil() as u32);
            }
            let wake = crate::wait(self.surface.waitable, want_frame, timeout);
            if !window::pump() {
                break;
            }
            if self.destroyed {
                continue;
            }
            let now = now_s();
            if let Some(p) = self.tooltip.as_mut() {
                p.tick(now);
            }
            if out.wake_at.is_some_and(|t| now >= t) {
                out.wake_at = None;
                out.redraw = true;
            }

            // ---- input
            for e in window::take_events(self.hwnd) {
                match &e {
                    WinEvent::Close => {
                        let mut cx = self.cx(&mut out, now, 0.0);
                        scene.close_requested(&mut cx);
                    }
                    WinEvent::Wake => {
                        // Cleared before the scene drains its channels, so data
                        // arriving during this frame posts a fresh wake.
                        self.wake_pending.store(false, Ordering::Release);
                        out.redraw = true;
                    }
                    WinEvent::DpiChanged { dpi, suggested } => {
                        self.dpi = *dpi as f32;
                        self.set_rect(*suggested)?;
                        let (w, h) = self.size_dip();
                        let mut cx = self.cx(&mut out, now, 0.0);
                        scene.resized(w, h, &mut cx);
                        out.redraw = true;
                    }
                    WinEvent::Resized { width, height } => {
                        let (cw, ch) = (
                            (self.rect.right - self.rect.left) as u32,
                            (self.rect.bottom - self.rect.top) as u32,
                        );
                        if *width > 0 && *height > 0 && (*width != cw || *height != ch) {
                            // Resized from outside (not by us): keep the top-left corner.
                            self.ensure_buffer(*width, *height)?;
                            self.rect.right = self.rect.left + *width as i32;
                            self.rect.bottom = self.rect.top + *height as i32;
                            let (w, h) = self.size_dip();
                            let mut cx = self.cx(&mut out, now, 0.0);
                            scene.resized(w, h, &mut cx);
                            out.redraw = true;
                        }
                    }
                    _ => {
                        if let Some(input) = translator.translate(&e, self.scale(), now) {
                            if matches!(input, Input::PointerMove { .. }) {
                                out.cursor = Cursor::Arrow;
                            }
                            let mut cx = self.cx(&mut out, now, 0.0);
                            scene.input(&input, &mut cx);
                            out.redraw = true;
                        }
                    }
                }
            }
            self.apply_requests(&mut out, &mut cursor)?;
            if out.close {
                unsafe { DestroyWindow(self.hwnd)? };
                self.destroyed = true;
                continue;
            }
            if !matches!(wake, crate::Wake::Frame) {
                // No buffer to render into yet; the next loop waits on it.
                continue;
            }

            // ---- frame
            let dt = (now - last_update).max(0.0) as f32;
            last_update = now;
            report.frames.frame_start(now, frame > 1 && !idle_gap);
            let t_cpu = now_s();
            out.redraw = false;
            out.animating = false;
            out.tooltip = None;
            {
                let mut cx = self.cx(&mut out, now, dt);
                scene.update(&mut cx);
            }
            if let Some((w, h)) = out.window_size.take() {
                let r = self.rect_for(w, h);
                if r != self.rect {
                    self.ensure_buffer((r.right - r.left) as u32, (r.bottom - r.top) as u32)?;
                    pending_rect = Some(r);
                    self.rect = r;
                    let (w, h) = self.size_dip();
                    let mut cx = self.cx(&mut out, now, dt);
                    scene.resized(w, h, &mut cx);
                }
            }
            self.surface.bind(&self.gfx);
            unsafe {
                self.gfx.dc.BeginDraw();
                self.gfx.dc.Clear(Some(&rgba(0, 0.0)));
            }
            {
                let (focus, focus_visible) = scene.focus_state();
                let (w, h) = self.size_dip();
                let mut dc = DrawCx {
                    gfx: &self.gfx,
                    theme: &self.theme,
                    fonts: &self.fonts,
                    now,
                    scale: self.scale(),
                    focus,
                    focus_visible,
                    viewport: crate::gfx::rect(0.0, 0.0, w, h),
                };
                scene.draw(&mut dc)?;
            }
            unsafe { self.gfx.dc.EndDraw(None, None)? };
            self.surface.present()?;
            // Move the window right after presenting the frame drawn for the
            // new size, so DWM picks up both in the same composition pass.
            if let Some(r) = pending_rect.take() {
                unsafe {
                    SetWindowPos(
                        self.hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOCOPYBITS,
                    )?;
                }
            }
            let p = scene.presence(now);
            if last_presence != Some(p) {
                let s = self.scale();
                self.surface.set_opacity(p.opacity)?;
                self.surface.set_transform(
                    p.scale,
                    p.origin.x * s,
                    p.origin.y * s,
                    0.0,
                    p.offset_y * s,
                )?;
                unsafe { self.gfx.dcomp.Commit()? };
                if last_presence.is_some_and(|l| l != p) || p != Presence::VISIBLE {
                    out.animating = true;
                }
                last_presence = Some(p);
            }
            // After the window moved, so the tooltip follows a growing pill.
            self.sync_tooltip(out.tooltip.as_ref(), now);
            if frame > 1 {
                report.frames.frame_cpu(((now_s() - t_cpu) * 1000.0) as f32);
            }
            if frame == 0 {
                report.first_present_ms = ms_since_process_start();
                unsafe {
                    self.gfx.dcomp.Commit()?;
                    let _ = ShowWindow(
                        self.hwnd,
                        if opts.no_activate {
                            SW_SHOWNOACTIVATE
                        } else {
                            SW_SHOW
                        },
                    );
                    if !opts.no_activate {
                        let _ = SetForegroundWindow(self.hwnd);
                    }
                    let _ = DwmFlush();
                }
                report.first_frame_ms = ms_since_process_start();
                report.mem_first_frame = mem_info();
            }
            idle_gap = !(out.animating || out.redraw || opts.continuous);
            // Scenes read actions in update(); anything left over is stale now.
            out.actions.clear();
            self.apply_requests(&mut out, &mut cursor)?;
            let m = mem_info();
            if m.private_bytes > report.mem_peak.private_bytes {
                report.mem_peak = m;
            }
            frame += 1;
            if out.close {
                unsafe { DestroyWindow(self.hwnd)? };
                self.destroyed = true;
            }
        }
        report.frame_count = frame;
        report.mem_end = mem_info();
        report.run_seconds = now_s() - start;
        report.display_refreshes = refreshes_at_start
            .zip(display_refresh_count())
            .map(|(a, b)| b.saturating_sub(a));
        Ok(report)
    }

    /// Shows, moves or hides the tooltip popup to match what the scene
    /// published this frame.
    fn sync_tooltip(&mut self, tip: Option<&Tooltip>, now: f64) {
        if tip.is_none() && self.tooltip.as_ref().is_none_or(|p| !p.is_visible()) {
            return;
        }
        if self.tooltip.is_none() && !self.tooltip_failed {
            match TooltipPopup::new(&self.gfx, self.hwnd, self.exclude_from_capture) {
                Ok(p) => self.tooltip = Some(p),
                Err(e) => {
                    eprintln!("host: tooltip window failed: {e}");
                    self.tooltip_failed = true;
                }
            }
        }
        let Some(popup) = self.tooltip.as_mut() else {
            return;
        };
        let r = match tip {
            Some(t) => popup.show(&self.gfx, &self.theme, t, self.rect, self.dpi),
            None => popup.hide(&self.gfx, now),
        };
        if let Err(e) = r {
            eprintln!("host: tooltip failed: {e}");
        }
    }

    fn cx<'a>(&'a self, out: &'a mut CxOut, now: f64, dt: f32) -> Cx<'a> {
        Cx {
            gfx: &self.gfx,
            theme: &self.theme,
            fonts: &self.fonts,
            now,
            dt,
            scale: self.dpi / 96.0,
            out,
        }
    }

    fn apply_requests(&mut self, out: &mut CxOut, cursor: &mut Cursor) -> Result<()> {
        if out.cursor != *cursor {
            *cursor = out.cursor;
            window::set_cursor(self.hwnd, *cursor);
        }
        if let Some(r) = out.ime_caret.take() {
            let s = self.scale();
            let px = RECT {
                left: (r.left * s) as i32,
                top: (r.top * s) as i32,
                right: (r.right * s) as i32,
                bottom: (r.bottom * s) as i32,
            };
            window::set_ime_caret(self.hwnd, Some(px));
        }
        Ok(())
    }
}

/// Steps `scene` on a simulated clock from 0 to `at` seconds at `fps`,
/// drawing every frame like the live loop does, and returns the last frame
/// (transparent background). `size_dip` is the initial client size and the
/// largest size the scene may request. Deterministic: the same arguments
/// give the same image.
pub fn render_offscreen(
    gfx: &Gfx,
    scene: &mut dyn Scene,
    theme: &Theme,
    size_dip: (f32, f32),
    dpi: f32,
    at: f64,
    fps: f64,
) -> Result<Offscreen> {
    let scale = dpi / 96.0;
    let (pw, ph) = (
        (size_dip.0 * scale).round() as u32,
        (size_dip.1 * scale).round() as u32,
    );
    let target = gfx.create_target_bitmap(pw, ph, dpi)?;
    let fonts = Fonts::new(gfx)?;
    let mut out = CxOut::default();
    let mut client = size_dip;
    {
        let mut cx = Cx {
            gfx,
            theme,
            fonts: &fonts,
            now: 0.0,
            dt: 0.0,
            scale,
            out: &mut out,
        };
        scene.resized(size_dip.0, size_dip.1, &mut cx);
    }
    let step = 1.0 / fps;
    let n = (at / step).ceil().max(0.0) as u64;
    let mut last = 0.0;
    for i in 0..=n {
        let now = (i as f64 * step).min(at);
        let dt = (now - last) as f32;
        last = now;
        out.tooltip = None;
        {
            let mut cx = Cx {
                gfx,
                theme,
                fonts: &fonts,
                now,
                dt,
                scale,
                out: &mut out,
            };
            scene.update(&mut cx);
        }
        if let Some((w, h)) = out.window_size.take() {
            client = (w.min(size_dip.0), h.min(size_dip.1));
            let mut cx = Cx {
                gfx,
                theme,
                fonts: &fonts,
                now,
                dt,
                scale,
                out: &mut out,
            };
            scene.resized(client.0, client.1, &mut cx);
        }
        unsafe {
            gfx.dc.SetTarget(&target);
            gfx.dc.SetDpi(dpi, dpi);
            gfx.dc.BeginDraw();
            gfx.dc.Clear(Some(&rgba(0, 0.0)));
        }
        let (focus, focus_visible) = scene.focus_state();
        let mut dc = DrawCx {
            gfx,
            theme,
            fonts: &fonts,
            now,
            scale,
            focus,
            focus_visible,
            viewport: crate::gfx::rect(0.0, 0.0, client.0, client.1),
        };
        scene.draw(&mut dc)?;
        unsafe { gfx.dc.EndDraw(None, None)? };
        out.actions.clear();
    }
    Ok(Offscreen {
        bitmap: target,
        client,
        tooltip: out.tooltip.take(),
    })
}

/// Result of [`render_offscreen`].
pub struct Offscreen {
    /// `size_dip` large; the scene's content occupies the top-left `client` area.
    pub bitmap: ID2D1Bitmap1,
    /// Client size the scene ended with (DIPs), after any size requests.
    pub client: (f32, f32),
    /// The tooltip visible in the last frame. It lives in a window of its
    /// own, so it is not part of `bitmap`; see [`crate::tooltip::Bubble`].
    pub tooltip: Option<Tooltip>,
}

/// Converts a DIP rect inside a window to client pixels.
pub fn to_px(r: Rect, scale: f32) -> RECT {
    RECT {
        left: (r.left * scale).floor() as i32,
        top: (r.top * scale).floor() as i32,
        right: (r.right * scale).ceil() as i32,
        bottom: (r.bottom * scale).ceil() as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A null HWND makes PostMessageW target this thread's own queue, so the
    /// test touches no other window.
    #[test]
    fn waker_posts_once_until_the_host_consumes_it() {
        let pending = Arc::new(AtomicBool::new(false));
        let waker = Waker {
            hwnd: 0,
            pending: pending.clone(),
        };
        waker.wake();
        assert!(pending.load(Ordering::Acquire));
        // Further wakes while one is in flight must not post again.
        waker.boxed()();
        waker.shared()();
        assert!(pending.load(Ordering::Acquire));
        pending.store(false, Ordering::Release);
        waker.wake();
        assert!(pending.load(Ordering::Acquire));
    }
}
