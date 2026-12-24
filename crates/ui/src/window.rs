//! Minimal Win32 window plumbing. Events go through a thread-local queue so
//! scene code never runs inside the window procedure (no re-entrancy
//! surprises while D2D is mid-frame). Coordinates are physical client pixels;
//! [`crate::host`] converts them to DIPs.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromWindow, PAINTSTRUCT,
    ScreenToClient,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_CURSORPOS,
    GCS_RESULTSTR, IME_COMPOSITION_STRING, ImmGetCompositionStringW, ImmGetContext,
    ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Input::Pointer::{
    EnableMouseInPointer, GetPointerInfo, GetPointerInfoHistory, POINTER_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result};

/// Modifier keys at the time of an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    pub fn current() -> Self {
        let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
        Self {
            ctrl: down(VK_CONTROL.0),
            shift: down(VK_SHIFT.0),
            alt: down(VK_MENU.0),
        }
    }

    /// Ctrl without Alt. AltGr arrives as Ctrl+Alt on German layouts and must
    /// type characters (`@`, `€`, `{`), not trigger shortcuts.
    pub fn ctrl_only(&self) -> bool {
        self.ctrl && !self.alt
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Primary,
    Secondary,
}

#[derive(Clone, Debug)]
pub enum WinEvent {
    /// `history` holds coalesced samples (oldest first) so fast pen strokes stay smooth.
    PointerDown {
        x: f32,
        y: f32,
        pen: bool,
        button: PointerButton,
        mods: Mods,
    },
    PointerMove {
        x: f32,
        y: f32,
        history: Vec<(f32, f32)>,
        down: bool,
        mods: Mods,
    },
    PointerUp {
        x: f32,
        y: f32,
        mods: Mods,
    },
    PointerLeave,
    /// `delta` in WHEEL_DELTA units (120 per notch; precision touchpads send less).
    Wheel {
        x: f32,
        y: f32,
        delta: i32,
        horizontal: bool,
    },
    KeyDown {
        vk: u16,
        repeat: bool,
        mods: Mods,
    },
    KeyUp {
        vk: u16,
    },
    /// A typed character after keyboard-layout translation (incl. dead keys).
    Char(char),
    ImeStart,
    /// In-progress composition; `cursor` is a UTF-16 offset into `text`.
    ImeComposition {
        text: String,
        cursor: usize,
    },
    ImeCommit(String),
    ImeEnd,
    Focus(bool),
    DpiChanged {
        dpi: u32,
        suggested: RECT,
    },
    Resized {
        width: u32,
        height: u32,
    },
    Close,
    /// Another thread has new data for the scene (see [`crate::host::Waker`]).
    Wake,
}

/// Posted by [`crate::host::Waker`]. Kept well away from WM_APP + 1, which the
/// daemon uses for the Copilot key fast path.
pub const WM_UI_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x40;

/// Per-window behaviour switches.
#[derive(Clone, Copy, Debug)]
pub struct WinFlags {
    /// Never take activation on click (demo runs must not steal focus).
    pub no_activate: bool,
    /// Extend client area over the whole window (custom-frame variant).
    pub custom_frame: bool,
    /// Keep the "active" look so DWM keeps a system backdrop while the window
    /// does not have focus.
    pub force_active: bool,
    /// Post WM_QUIT when the window is destroyed (one main window per process).
    pub quit_on_destroy: bool,
}

impl Default for WinFlags {
    fn default() -> Self {
        Self {
            no_activate: false,
            custom_frame: false,
            force_active: false,
            quit_on_destroy: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Cursor {
    #[default]
    Arrow,
    IBeam,
    Hand,
    Cross,
}

impl Cursor {
    fn id(self) -> PCWSTR {
        match self {
            Cursor::Arrow => IDC_ARROW,
            Cursor::IBeam => IDC_IBEAM,
            Cursor::Hand => IDC_HAND,
            Cursor::Cross => IDC_CROSS,
        }
    }
}

struct WinState {
    flags: WinFlags,
    cursor: Cell<Cursor>,
    /// Caret rectangle (client pixels) for placing IME candidate windows.
    ime_rect: Cell<Option<RECT>>,
    high_surrogate: Cell<u16>,
}

thread_local! {
    static EVENTS: RefCell<VecDeque<(HWND, WinEvent)>> = const { RefCell::new(VecDeque::new()) };
}

/// Takes all queued events of `hwnd`; events of other windows stay queued.
pub fn take_events(hwnd: HWND) -> Vec<WinEvent> {
    EVENTS.with(|q| {
        let mut q = q.borrow_mut();
        let mut out = Vec::new();
        q.retain(|(h, e)| {
            if *h == hwnd {
                out.push(e.clone());
                false
            } else {
                true
            }
        });
        out
    })
}

fn push(hwnd: HWND, e: WinEvent) {
    EVENTS.with(|q| q.borrow_mut().push_back((hwnd, e)));
}

/// Process-wide setup; call first. Per-monitor-v2 DPI awareness must be set
/// before any window or DXGI call (Desktop Duplication refuses to work for
/// DPI-unaware processes), and mouse-in-pointer gives one input path for
/// mouse, pen and touch.
pub fn init_process() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnableMouseInPointer(true);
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

    fn from_handle(handle: HMONITOR) -> Self {
        unsafe {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(handle, &mut mi);
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            Self {
                handle,
                rect: mi.rcMonitor,
                work: mi.rcWork,
                dpi: dx,
            }
        }
    }
}

pub fn primary_monitor() -> MonitorInfo {
    MonitorInfo::from_handle(unsafe {
        MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
    })
}

/// The monitor under the mouse cursor: where the user is looking when they
/// press the hotkey.
pub fn monitor_at_cursor() -> MonitorInfo {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        MonitorInfo::from_handle(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST))
    }
}

pub fn monitor_of_window(hwnd: HWND) -> MonitorInfo {
    MonitorInfo::from_handle(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
}

/// Creates a window whose events go to the thread-local queue.
pub fn create_window(
    class: &str,
    title: &str,
    ex_style: WINDOW_EX_STYLE,
    style: WINDOW_STYLE,
    r: RECT,
    flags: WinFlags,
) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = HSTRING::from(class);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // Fails harmlessly when the class already exists (second window).
        RegisterClassExW(&wc);
        let state = Box::new(WinState {
            flags,
            cursor: Cell::new(Cursor::Arrow),
            ime_rect: Cell::new(None),
            high_surrogate: Cell::new(0),
        });
        let state_ptr = Box::into_raw(state);
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            &HSTRING::from(title),
            style,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(instance.into()),
            Some(state_ptr as *const _),
        );
        if hwnd.is_err() {
            drop(Box::from_raw(state_ptr));
        }
        hwnd
    }
}

fn state<'a>(hwnd: HWND) -> Option<&'a WinState> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WinState;
    // SAFETY: set in WM_NCCREATE from a Box that lives until WM_NCDESTROY.
    unsafe { p.as_ref() }
}

/// Cursor shown while the pointer is over the client area.
pub fn set_cursor(hwnd: HWND, c: Cursor) {
    if let Some(s) = state(hwnd)
        && s.cursor.replace(c) != c
    {
        unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            if WindowFromPoint(p) == hwnd
                && let Ok(h) = LoadCursorW(None, c.id())
            {
                SetCursor(Some(h));
            }
        }
    }
}

/// Tells the IME where the caret is (client pixels), so candidate lists
/// appear next to the text being composed.
pub fn set_ime_caret(hwnd: HWND, r: Option<RECT>) {
    if let Some(s) = state(hwnd) {
        s.ime_rect.set(r);
        if r.is_some() {
            position_ime(hwnd, s);
        }
    }
}

fn position_ime(hwnd: HWND, s: &WinState) {
    let Some(r) = s.ime_rect.get() else { return };
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return;
        }
        let cf = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: POINT {
                x: r.left,
                y: r.top,
            },
            rcArea: r,
        };
        let _ = ImmSetCompositionWindow(himc, &cf);
        let cand = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT {
                x: r.left,
                y: r.bottom,
            },
            rcArea: r,
        };
        let _ = ImmSetCandidateWindow(himc, &cand);
        let _ = ImmReleaseContext(hwnd, himc);
    }
}

fn ime_string(hwnd: HWND, kind: IME_COMPOSITION_STRING) -> String {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return String::new();
        }
        let bytes = ImmGetCompositionStringW(himc, kind, None, 0);
        let mut s = String::new();
        if bytes > 0 {
            let mut buf = vec![0u16; bytes as usize / 2];
            ImmGetCompositionStringW(himc, kind, Some(buf.as_mut_ptr() as *mut _), bytes as u32);
            s = String::from_utf16_lossy(&buf);
        }
        let _ = ImmReleaseContext(hwnd, himc);
        s
    }
}

fn ime_cursor(hwnd: HWND) -> usize {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return 0;
        }
        let pos = ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0);
        let _ = ImmReleaseContext(hwnd, himc);
        pos.max(0) as usize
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

const POINTER_FLAG_INCONTACT: u32 = 0x0000_0004;
const POINTER_FLAG_SECONDBUTTON: u32 = 0x0000_0020;
const ISC_SHOWUICOMPOSITIONWINDOW: isize = 0x8000_0000u32 as i32 as isize;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let Some(st) = state(hwnd) else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        let flags = st.flags;
        match msg {
            WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
                let id = loword(wp.0);
                let mut info = POINTER_INFO::default();
                if GetPointerInfo(id, &mut info).is_ok() {
                    let (x, y) = pointer_client_pos(hwnd, &info);
                    let pen = info.pointerType == PT_PEN;
                    let mods = Mods::current();
                    match msg {
                        WM_POINTERDOWN => {
                            // Keep receiving moves while dragging outside the window.
                            SetCapture(hwnd);
                            let button = if info.pointerFlags.0 & POINTER_FLAG_SECONDBUTTON != 0 {
                                PointerButton::Secondary
                            } else {
                                PointerButton::Primary
                            };
                            push(
                                hwnd,
                                WinEvent::PointerDown {
                                    x,
                                    y,
                                    pen,
                                    button,
                                    mods,
                                },
                            );
                        }
                        WM_POINTERUP => {
                            let _ = ReleaseCapture();
                            push(hwnd, WinEvent::PointerUp { x, y, mods });
                        }
                        _ => {
                            let mut history = Vec::new();
                            if info.historyCount > 1 {
                                let mut count = info.historyCount.min(64);
                                let mut buf = vec![POINTER_INFO::default(); count as usize];
                                if GetPointerInfoHistory(id, &mut count, Some(buf.as_mut_ptr()))
                                    .is_ok()
                                {
                                    // History is newest-first; the newest equals `info`.
                                    for h in buf[..count as usize].iter().skip(1).rev() {
                                        history.push(pointer_client_pos(hwnd, h));
                                    }
                                }
                            }
                            let down = (info.pointerFlags.0 & POINTER_FLAG_INCONTACT) != 0;
                            push(
                                hwnd,
                                WinEvent::PointerMove {
                                    x,
                                    y,
                                    history,
                                    down,
                                    mods,
                                },
                            );
                        }
                    }
                }
                LRESULT(0)
            }
            WM_POINTERLEAVE | WM_MOUSELEAVE => {
                push(hwnd, WinEvent::PointerLeave);
                LRESULT(0)
            }
            WM_POINTERWHEEL | WM_POINTERHWHEEL | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16 as i32;
                let mut p = POINT {
                    x: (lp.0 & 0xffff) as u16 as i16 as i32,
                    y: ((lp.0 >> 16) & 0xffff) as u16 as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut p);
                let horizontal = msg == WM_POINTERHWHEEL || msg == WM_MOUSEHWHEEL;
                push(
                    hwnd,
                    WinEvent::Wheel {
                        x: p.x as f32,
                        y: p.y as f32,
                        delta,
                        horizontal,
                    },
                );
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let repeat = (lp.0 >> 30) & 1 == 1;
                push(
                    hwnd,
                    WinEvent::KeyDown {
                        vk: wp.0 as u16,
                        repeat,
                        mods: Mods::current(),
                    },
                );
                if msg == WM_SYSKEYDOWN {
                    // Alt+F4 and friends.
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                LRESULT(0)
            }
            WM_KEYUP | WM_SYSKEYUP => {
                push(hwnd, WinEvent::KeyUp { vk: wp.0 as u16 });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            // None of these windows has a menu: releasing Alt after a shortcut
            // such as Alt+Space must not leave the keyboard in menu mode.
            WM_SYSCOMMAND if (wp.0 & 0xFFF0) as u32 == SC_KEYMENU => LRESULT(0),
            WM_CHAR => {
                let u = wp.0 as u16;
                if (0xD800..0xDC00).contains(&u) {
                    st.high_surrogate.set(u);
                } else {
                    let c = if (0xDC00..0xE000).contains(&u) {
                        let hi = st.high_surrogate.replace(0);
                        char::decode_utf16([hi, u]).next().and_then(|r| r.ok())
                    } else {
                        char::from_u32(u as u32)
                    };
                    // Control characters (Ctrl+A = 0x01, Ctrl+Backspace = 0x7F,
                    // Enter, Tab, Esc) are handled as key events instead.
                    if let Some(c) = c.filter(|c| !c.is_control()) {
                        push(hwnd, WinEvent::Char(c));
                    }
                }
                LRESULT(0)
            }
            WM_IME_SETCONTEXT => {
                // We draw the composition string inline ourselves.
                let lp = LPARAM(lp.0 & !ISC_SHOWUICOMPOSITIONWINDOW);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_IME_STARTCOMPOSITION => {
                position_ime(hwnd, st);
                push(hwnd, WinEvent::ImeStart);
                LRESULT(0)
            }
            WM_IME_COMPOSITION => {
                let bits = lp.0 as u32;
                if bits & GCS_RESULTSTR.0 != 0 {
                    push(hwnd, WinEvent::ImeCommit(ime_string(hwnd, GCS_RESULTSTR)));
                }
                if bits & GCS_COMPSTR.0 != 0 {
                    let text = ime_string(hwnd, GCS_COMPSTR);
                    let cursor = ime_cursor(hwnd);
                    push(hwnd, WinEvent::ImeComposition { text, cursor });
                }
                position_ime(hwnd, st);
                // Not passing it on: DefWindowProc would also send the result
                // as WM_IME_CHAR/WM_CHAR and it would be inserted twice.
                LRESULT(0)
            }
            WM_IME_ENDCOMPOSITION => {
                push(hwnd, WinEvent::ImeEnd);
                LRESULT(0)
            }
            WM_SETFOCUS => {
                push(hwnd, WinEvent::Focus(true));
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                push(hwnd, WinEvent::Focus(false));
                LRESULT(0)
            }
            WM_SETCURSOR if loword(lp.0 as usize) == HTCLIENT => {
                if let Ok(h) = LoadCursorW(None, st.cursor.get().id()) {
                    SetCursor(Some(h));
                }
                LRESULT(1)
            }
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                push(
                    hwnd,
                    WinEvent::DpiChanged {
                        dpi: loword(wp.0),
                        suggested: r,
                    },
                );
                LRESULT(0)
            }
            WM_SIZE => {
                push(
                    hwnd,
                    WinEvent::Resized {
                        width: loword(lp.0 as usize),
                        height: ((lp.0 >> 16) & 0xffff) as u32,
                    },
                );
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
                push(hwnd, WinEvent::Close);
                LRESULT(0)
            }
            WM_UI_WAKE => {
                push(hwnd, WinEvent::Wake);
                LRESULT(0)
            }
            WM_DESTROY => {
                if flags.quit_on_destroy {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WinState;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if !p.is_null() {
                    drop(Box::from_raw(p));
                }
                DefWindowProcW(hwnd, msg, wp, lp)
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
            // Turns key presses into WM_CHAR, including dead-key composition
            // (`^` + `e` = `ê`) and AltGr characters of the active layout.
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        true
    }
}
