//! Win32 pieces Slint does not cover: window handle, icon, title bar colours and the
//! memory of the process.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_ALL, FLASHW_TIMERNOFG, FLASHWINFO, FlashWindowEx, GetSystemMetrics, ICON_BIG,
    ICON_SMALL, IMAGE_ICON, IsWindowVisible, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON, SM_CXSMICON,
    SendMessageW, SetForegroundWindow, WM_SETICON,
};
use windows::core::{BOOL, PCWSTR};

/// The native window behind a Slint window.
pub fn hwnd(window: &slint::Window) -> Option<HWND> {
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

pub fn is_visible(hwnd: HWND) -> bool {
    // SAFETY: a plain query; a stale handle only yields false.
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

/// Uses the icon embedded in the exe (resource 1) for the title bar and taskbar.
pub fn set_icon(hwnd: HWND) {
    // SAFETY: plain calls with a valid window; the shared icon handles live as long
    // as the module.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetrics(metric);
            if let Ok(icon) = LoadImageW(
                Some(module.into()),
                // MAKEINTRESOURCE(1): the resource id travels as a pointer value.
                PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    }
}

/// Dark or light title bar in the colour of the window background, so the title
/// bar and the navigation pane read as one surface like in Windows 11 apps.
pub fn style_title_bar(hwnd: HWND, dark: bool) {
    let dark_flag = BOOL::from(dark);
    // COLORREF is 0x00BBGGRR.
    let caption: u32 = if dark { 0x0020_2020 } else { 0x00f3_f3f3 };
    // SAFETY: the attribute buffers live on the stack for the duration of the calls.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_flag as *const BOOL as *const _,
            size_of::<BOOL>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const u32 as *const _,
            size_of::<u32>() as u32,
        );
    }
}

/// Brings the window to the front and flashes its taskbar button until the user looks
/// at it. Windows only lets a program take the foreground if the one in front allowed
/// it (`AllowSetForegroundWindow`); otherwise the flashing is what remains.
pub fn demand_attention(hwnd: HWND) {
    // SAFETY: plain calls with a valid window; the struct lives on the stack.
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let info = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        let _ = FlashWindowEx(&info);
    }
}

/// Whether the dark scheme is in effect for `theme` (`System` follows Windows).
pub fn is_dark(theme: emberwick_core::config::Theme) -> bool {
    use emberwick_core::config::Theme;
    match theme {
        Theme::Light => false,
        Theme::Dark => true,
        Theme::System => emberwick_ui::theme::system_mode() == emberwick_ui::theme::Mode::Dark,
    }
}

/// Private bytes and working set of this process.
pub fn memory() -> (u64, u64) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the counters struct is sized and owned here.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    if ok.is_err() {
        return (0, 0);
    }
    (c.PrivateUsage as u64, c.WorkingSetSize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_query_works() {
        let (private, ws) = memory();
        assert!(private > 0 && ws > 0);
    }
}
