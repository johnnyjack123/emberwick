//! Single instance: a second start brings the running window to the front.
//!
//! A named mutex decides who runs; the running instance tags its window with a
//! window property, which a second instance finds with `EnumWindows`. Slint's
//! window class name is not ours to choose, hence the property.

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetPropW, IsIconic, RemovePropW, SW_RESTORE, SetForegroundWindow, SetPropW,
    ShowWindow,
};
use windows::core::{BOOL, HSTRING};

/// Held for the life of the process by the first instance.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMutexW.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `Some` if this is the first instance under the mutex `name` (`Local\…`).
pub fn acquire(name: &str) -> Option<Instance> {
    let name = HSTRING::from(name);
    // SAFETY: plain call; the name outlives it.
    let handle = unsafe { CreateMutexW(None, false, &name) }.ok()?;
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

/// Tags our window with `property` so a second instance can find it.
pub fn mark(hwnd: HWND, property: &str) {
    // SAFETY: valid window; the property value is a non-zero marker, not a handle.
    unsafe {
        let _ = SetPropW(
            hwnd,
            &HSTRING::from(property),
            Some(HANDLE(std::ptr::without_provenance_mut(1))),
        );
    }
}

/// Removes the tag again: a closing window stops taking over from new instances.
pub fn unmark(hwnd: HWND, property: &str) {
    // SAFETY: plain call; a stale handle only fails.
    unsafe {
        let _ = RemovePropW(hwnd, &HSTRING::from(property));
    }
}

/// The window tagged with `property`, if one exists.
pub fn find(property: &str) -> Option<HWND> {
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
        name: HSTRING::from(property),
        found: None,
    };
    // SAFETY: `search` outlives the enumeration.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

/// What a second start asks for (`key`: "Page", "Install"), left on the running window as
/// value + 1 under `{property}.{key}`.
fn request_property(property: &str, key: &str) -> HSTRING {
    HSTRING::from(format!("{property}.{key}"))
}

/// Leaves `page` on the window tagged with `property`; it takes it with
/// [`take_requested_page`] when it gets the focus. False if there is no such window.
pub fn request_page(property: &str, page: i32) -> bool {
    request(property, "Page", page)
}

/// The page a second start asked for, once.
pub fn take_requested_page(hwnd: HWND, property: &str) -> Option<i32> {
    take_request(hwnd, property, "Page")
}

/// Leaves `value` (0 or more) under `key` on the window tagged with `property`; it takes it
/// with [`take_request`] when it gets the focus. False if there is no such window.
pub fn request(property: &str, key: &str, value: i32) -> bool {
    let Some(hwnd) = find(property) else {
        return false;
    };
    set_request(hwnd, property, key, value);
    true
}

fn set_request(hwnd: HWND, property: &str, key: &str, value: i32) {
    // SAFETY: a window of the running instance; the value is a number, not a handle.
    unsafe {
        let value = HANDLE(std::ptr::without_provenance_mut(value.max(0) as usize + 1));
        let _ = SetPropW(hwnd, &request_property(property, key), Some(value));
    }
}

/// What a second start left under `key`, once.
pub fn take_request(hwnd: HWND, property: &str, key: &str) -> Option<i32> {
    let name = request_property(property, key);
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

/// Finds the window of the running instance and, with `to_front`, brings it to the
/// front. Development runs pass `false`: they must not take the user's focus.
pub fn activate_existing(property: &str, to_front: bool) -> bool {
    let Some(hwnd) = find(property) else {
        return false;
    };
    if !to_front {
        return true;
    }
    // SAFETY: plain calls on a window of another process. We were just started by the
    // user (or by a program that allows us the foreground), so Windows lets us hand
    // the foreground on.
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
    fn second_acquire_fails_while_the_first_lives() {
        let name = format!("Local\\Emberwick.Test.{}", std::process::id());
        let first = acquire(&name).expect("first instance");
        assert!(acquire(&name).is_none());
        drop(first);
        assert!(acquire(&name).is_some());
        assert!(find("Emberwick.Test.NoSuchWindow").is_none());
    }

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
        let property = "Emberwick.Test.Pages";
        assert_eq!(take_requested_page(hwnd, property), None);
        set_request(hwnd, property, "Page", 6);
        assert_eq!(take_requested_page(hwnd, property), Some(6));
        assert_eq!(take_requested_page(hwnd, property), None);
        set_request(hwnd, property, "Page", 0);
        assert_eq!(take_requested_page(hwnd, property), Some(0));
        // Another request travels beside the page and is taken on its own.
        set_request(hwnd, property, "Page", 8);
        set_request(hwnd, property, "Install", 3);
        assert_eq!(take_request(hwnd, property, "Install"), Some(3));
        assert_eq!(take_request(hwnd, property, "Install"), None);
        assert_eq!(take_requested_page(hwnd, property), Some(8));
        // SAFETY: our window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
