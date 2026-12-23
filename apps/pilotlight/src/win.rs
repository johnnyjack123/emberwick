//! Small Win32 helpers shared by the daemon and the workers.

use windows::Win32::Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW, WNDPROC,
};
use windows::core::PCWSTR;

pub fn instance() -> HINSTANCE {
    // SAFETY: querying the module handle of our own exe cannot fail meaningfully.
    unsafe { GetModuleHandleW(None) }
        .map(Into::into)
        .unwrap_or_default()
}

/// Registers a window class and creates one invisible window of it.
pub fn create_window(
    class: PCWSTR,
    title: PCWSTR,
    wndproc: WNDPROC,
    ex_style: WINDOW_EX_STYLE,
    style: WINDOW_STYLE,
    parent: Option<HWND>,
) -> windows::core::Result<HWND> {
    let wc = WNDCLASSW {
        lpfnWndProc: wndproc,
        hInstance: instance(),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: `wc` and the strings are valid for the calls; the class outlives the window.
    unsafe {
        RegisterClassW(&wc);
        CreateWindowExW(
            ex_style,
            class,
            title,
            style,
            0,
            0,
            0,
            0,
            parent,
            None,
            Some(instance()),
            None,
        )
    }
}

/// A kernel handle closed on drop.
pub struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: we own the handle and close it exactly once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// `LOWORD` / `HIWORD` style helpers for message parameters.
pub fn loword(v: usize) -> u32 {
    (v & 0xFFFF) as u32
}

/// Signed X/Y packed into a `WPARAM`/`LPARAM` (`GET_X_LPARAM`, `GET_Y_LPARAM`).
pub fn point_from(v: usize) -> (i32, i32) {
    (
        (v & 0xFFFF) as u16 as i16 as i32,
        ((v >> 16) & 0xFFFF) as u16 as i16 as i32,
    )
}
