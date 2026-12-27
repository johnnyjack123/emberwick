//! App identity, paths, configuration and the message contract between the processes.
//!
//! The resident process links this crate, so it stays small: no async runtime, no
//! logging framework, nothing that allocates at startup beyond what is used.

pub mod app;
pub mod com;
pub mod config;
pub mod files;
pub mod hotkey;
pub mod i18n;
pub mod ipc;
pub mod log;
pub mod paths;
pub mod privacy;
pub mod sched;
pub mod shortcut;
pub mod test_assets;
pub mod time;
pub mod user;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

/// Null-terminated UTF-16 for Win32 calls.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Reads a null-terminated UTF-16 string.
///
/// # Safety
/// `ptr` must be null or point to a null-terminated UTF-16 string.
pub unsafe fn from_wide_ptr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the caller guarantees a terminating null within the allocation.
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
}
