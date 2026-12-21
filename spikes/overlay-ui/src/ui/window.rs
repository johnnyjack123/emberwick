//! Minimal Win32 window plumbing: one window per process, events go through a
//! thread-local queue so the scene code never runs inside the window procedure
//! (no re-entrancy surprises while D2D is mid-frame).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, ScreenToClient, BeginPaint, EndPaint, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::Pointer::{GetPointerInfo, GetPointerInfoHistory, POINTER_INFO};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

#[derive(Clone, Debug)]
pub enum Event {
    /// Client-area physical pixels. `history` holds coalesced samples
    /// (oldest first) so fast pen strokes stay smooth.
    PointerDown { x: f32, y: f32, pen: bool },
    PointerMove { x: f32, y: f32, history: Vec<(f32, f32)>, down: bool },
    PointerUp { x: f32, y: f32 },
    PointerLeave,
    Key(u32),
    Close,
}

#[derive(Clone, Copy, Default)]
pub struct WinFlags {
    /// Never take activation on click (demo runs must not steal focus).
    pub no_activate: bool,
    /// Extend client area over the whole window (frame-style pill variant).
    pub custom_frame: bool,
    /// Keep the "active" look so DWM keeps the acrylic backdrop while the
    /// window does not have focus.
    pub force_active: bool,
}

thread_local! {
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static FLAGS: Cell<WinFlags> = const { Cell::new(WinFlags { no_activate: false, custom_frame: false, force_active: false }) };
}

pub fn set_flags(f: WinFlags) {
    FLAGS.with(|c| c.set(f));
}

pub fn take_events() -> Vec<Event> {
    EVENTS.with(|q| q.borrow_mut().drain(..).collect())
}

fn push(e: Event) {
    EVENTS.with(|q| q.borrow_mut().push_back(e));
}

/// Must run before any window or DXGI call: Desktop Duplication refuses to
/// work for DPI-unaware processes, and PMv2 gives us physical pixels everywhere.
pub fn enable_per_monitor_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MonitorInfo {
    pub handle: HMONITOR,
    pub rect: RECT,
    pub work: RECT,
    pub dpi: u32,
}

impl MonitorInfo {
    pub fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }
}

pub fn primary_monitor() -> MonitorInfo {
    unsafe {
        let handle = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(handle, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        MonitorInfo { handle, rect: mi.rcMonitor, work: mi.rcWork, dpi: dx }
    }
}

pub fn create_window(class: PCWSTR, ex_style: WINDOW_EX_STYLE, style: WINDOW_STYLE, r: RECT, cursor: PCWSTR) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, cursor)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            ex_style,
            class,
            w!("Circle to Search spike"),
            style,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

fn loword(v: usize) -> u32 {
    (v & 0xffff) as u32
}

fn pointer_client_pos(hwnd: HWND, info: &POINTER_INFO) -> (f32, f32) {
    let mut p = info.ptPixelLocation;
    unsafe {
        let _ = ScreenToClient(hwnd, &mut p);
    }
    (p.x as f32, p.y as f32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let flags = FLAGS.with(|c| c.get());
        match msg {
            WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
                let id = loword(wp.0);
                let mut info = POINTER_INFO::default();
                if GetPointerInfo(id, &mut info).is_ok() {
                    let (x, y) = pointer_client_pos(hwnd, &info);
                    let pen = info.pointerType == PT_PEN;
                    match msg {
                        WM_POINTERDOWN => push(Event::PointerDown { x, y, pen }),
                        WM_POINTERUP => push(Event::PointerUp { x, y }),
                        _ => {
                            let mut history = Vec::new();
                            if info.historyCount > 1 {
                                let mut count = info.historyCount.min(64);
                                let mut buf = vec![POINTER_INFO::default(); count as usize];
                                if GetPointerInfoHistory(id, &mut count, Some(buf.as_mut_ptr())).is_ok() {
                                    // History is newest-first; the newest equals `info`.
                                    for h in buf[..count as usize].iter().skip(1).rev() {
                                        history.push(pointer_client_pos(hwnd, h));
                                    }
                                }
                            }
                            let down = (info.pointerFlags.0 & 0x0000_0004) != 0; // POINTER_FLAG_INCONTACT
                            push(Event::PointerMove { x, y, history, down });
                        }
                    }
                }
                LRESULT(0)
            }
            WM_POINTERLEAVE => {
                push(Event::PointerLeave);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                push(Event::Key(wp.0 as u32));
                LRESULT(0)
            }
            WM_MOUSEACTIVATE if flags.no_activate => LRESULT(MA_NOACTIVATE as isize),
            WM_NCACTIVATE if flags.force_active => DefWindowProcW(hwnd, msg, WPARAM(1), lp),
            WM_NCCALCSIZE if flags.custom_frame && wp.0 != 0 => LRESULT(0),
            WM_NCHITTEST if flags.custom_frame => LRESULT(HTCLIENT as isize),
            WM_PAINT => {
                // Content comes from DirectComposition; only acknowledge the
                // paint. BeginPaint/EndPaint rather than ValidateRect: for a
                // WS_EX_LAYERED window ValidateRect left the update region set
                // and WM_PAINT repeated forever (measured, starved the loop).
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_CLOSE => {
                push(Event::Close);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Drains the message queue. Returns false once WM_QUIT arrived.
pub fn pump() -> bool {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        true
    }
}
