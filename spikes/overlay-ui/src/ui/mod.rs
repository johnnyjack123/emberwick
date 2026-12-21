//! Rendering, animation and window plumbing shared by the overlay and the pill.
//! Kept free of scene logic so it can become the `ui` crate in phase 1.
// Some helpers (easings, setters) are only used by one of the two binaries'
// scenes or are kept for the shared crate; don't warn about them here.
#![allow(dead_code)]

pub mod anim;
pub mod gfx;
pub mod glow;
pub mod metrics;
pub mod surface;
pub mod text;
pub mod theme;
pub mod window;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::UI::WindowsAndMessaging::{MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT};

pub enum Wake {
    /// The swap chain can take a new frame: render now.
    Frame,
    /// Input or other messages arrived.
    Messages,
}

/// Sleeps until the next vsync slot (if `want_frame`) or input.
/// The waitable must only be waited on when we will render afterwards: it is a
/// semaphore, and consuming a signal without presenting would stall the chain.
pub fn wait(waitable: HANDLE, want_frame: bool, timeout_ms: u32) -> Wake {
    unsafe {
        let handles = [waitable];
        let r = MsgWaitForMultipleObjectsEx(
            if want_frame { Some(&handles) } else { None },
            timeout_ms,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        );
        if want_frame && r == WAIT_OBJECT_0 { Wake::Frame } else { Wake::Messages }
    }
}
