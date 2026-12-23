//! Owned kernel handles.

use windows::Win32::Foundation::{CloseHandle, HANDLE};

/// A kernel handle closed on drop.
pub struct OwnedHandle(pub HANDLE);

// SAFETY: kernel handles belong to the process, not to a thread; any thread may
// wait on, use or close them.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: we own the handle and close it once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}
