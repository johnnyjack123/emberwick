//! Single instance: a second start brings the running window to the front.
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
    EnumWindows, GetPropW, IsIconic, SW_RESTORE, SetForegroundWindow, SetPropW, ShowWindow,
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
    if std::env::var_os(pilotlight_core::paths::ENV_DATA_DIR).is_none() {
        return String::new();
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    pilotlight_core::paths::data_dir().hash(&mut h);
    format!(".{:016x}", h.finish())
}

fn mutex_name() -> HSTRING {
    HSTRING::from(format!(
        "Local\\{}.App{}",
        pilotlight_core::app::APP_ID,
        suffix()
    ))
}

fn property_name() -> HSTRING {
    HSTRING::from(format!("{}.App{}", pilotlight_core::app::APP_ID, suffix()))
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

/// Tags our window so a second instance can find it.
pub fn mark(hwnd: HWND) {
    // SAFETY: valid window; the property value is a non-zero marker, not a handle.
    unsafe {
        let _ = SetPropW(hwnd, &property_name(), Some(HANDLE(std::ptr::without_provenance_mut(1))));
    }
}

/// Finds the window of the running instance and, with `to_front`, brings it to the
/// front. Development runs pass `false`: they must not take the user's focus.
pub fn activate_existing(to_front: bool) -> bool {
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
    fn second_acquire_fails_while_the_first_lives() {
        let name = HSTRING::from(format!("Local\\CircleToSearch.Test.{}", std::process::id()));
        let first = acquire_named(&name).expect("first instance");
        assert!(acquire_named(&name).is_none());
        drop(first);
        assert!(acquire_named(&name).is_some());
    }
}
