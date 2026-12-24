//! Single instance: a second start brings the running window to the front, on the
//! page it was asked for (`--page`).
//!
//! A named mutex decides who runs; the running instance tags its window with a
//! window property, which a second instance finds with `EnumWindows`. Slint's
//! window class name is not ours to choose, hence the property.

use std::hash::{Hash, Hasher};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetPropW, IsIconic, RemovePropW, SW_RESTORE, SetForegroundWindow, SetPropW,
    ShowWindow,
};
use windows::core::{BOOL, HSTRING};

pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMutexW.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Instances with redirected data folders (development, tests) are separate from
/// the user's own, so a test run never hands over to the real app.
fn suffix() -> String {
    if std::env::var_os(emberwick_core::paths::ENV_DATA_DIR).is_none() {
        return String::new();
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    emberwick_core::paths::data_dir().hash(&mut h);
    format!(".{:016x}", h.finish())
}

fn mutex_name() -> HSTRING {
    HSTRING::from(format!(
        "Local\\{}.App{}",
        emberwick_core::app::APP_ID,
        suffix()
    ))
}

fn property_name() -> HSTRING {
    HSTRING::from(format!("{}.App{}", emberwick_core::app::APP_ID, suffix()))
}

/// `Some` if this is the first instance; keep it alive for the life of the process.
pub fn acquire() -> Option<Instance> {
    acquire_named(&mutex_name())
}

fn acquire_named(name: &HSTRING) -> Option<Instance> {
    // SAFETY: plain call; the name outlives it.
    let handle = unsafe { CreateMutexW(None, false, name) }.ok()?;
    // SAFETY: reads the thread's last error right after the call that set it.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: we own this handle.
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }
    Some(Instance(handle))
}

/// The page a second start asks for, stored on the running window as page + 1.
fn page_property() -> HSTRING {
    HSTRING::from(format!("{}.App.Page{}", emberwick_core::app::APP_ID, suffix()))
}

/// The page a second start asked for, once; checked when the window gets the focus.
pub fn take_requested_page(hwnd: HWND) -> Option<i32> {
    let name = page_property();
    // SAFETY: our own window; the property is a number, not a handle.
    unsafe {
        let value = GetPropW(hwnd, &name);
        if value.is_invalid() {
            return None;
        }
        let _ = RemovePropW(hwnd, &name);
        Some(value.0 as usize as i32 - 1)
    }
}

fn request_page(hwnd: HWND, page: i32) {
    // SAFETY: a window of the running instance; the value is a number.
    unsafe {
        let value = HANDLE(std::ptr::without_provenance_mut(page as usize + 1));
        let _ = SetPropW(hwnd, &page_property(), Some(value));
    }
}

/// Tags our window so a second instance can find it.
pub fn mark(hwnd: HWND) {
    // SAFETY: valid window; the property value is a non-zero marker, not a handle.
    unsafe {
        let _ = SetPropW(hwnd, &property_name(), Some(HANDLE(std::ptr::without_provenance_mut(1))));
    }
}

/// Finds the window of the running instance and, with `to_front`, brings it to the
/// front. Development runs pass `false`: they must not take the user's focus.
pub fn activate_existing(to_front: bool, page: Option<i32>) -> bool {
    struct Search {
        name: HSTRING,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam points to the Search on the caller's stack for the whole enumeration.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        // SAFETY: GetPropW only reads.
        if !unsafe { GetPropW(hwnd, &search.name) }.is_invalid() {
            search.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search {
        name: property_name(),
        found: None,
    };
    // SAFETY: `search` outlives the enumeration.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize));
    }
    let Some(hwnd) = search.found else {
        return false;
    };
    if let Some(page) = page.filter(|p| *p >= 0) {
        request_page(hwnd, page);
    }
    if !to_front {
        return true;
    }
    // SAFETY: plain calls on a window of another process. We were just started by
    // the user (or by the daemon, which allows us the foreground), so Windows lets
    // us hand the foreground on.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_requested_page_is_taken_once() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        // SAFETY: a message-only window of this test, destroyed at the end.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();
        assert_eq!(take_requested_page(hwnd), None);
        request_page(hwnd, 4);
        assert_eq!(take_requested_page(hwnd), Some(4));
        assert_eq!(take_requested_page(hwnd), None);
        request_page(hwnd, 0);
        assert_eq!(take_requested_page(hwnd), Some(0));
        // SAFETY: our window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn second_acquire_fails_while_the_first_lives() {
        let name = HSTRING::from(format!("Local\\Emberwick.Test.{}", std::process::id()));
        let first = acquire_named(&name).expect("first instance");
        assert!(acquire_named(&name).is_none());
        drop(first);
        assert!(acquire_named(&name).is_some());
    }
}
