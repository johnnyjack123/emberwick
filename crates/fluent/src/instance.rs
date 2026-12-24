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
}
