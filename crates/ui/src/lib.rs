//! Hand-drawn UI toolkit on DirectComposition, Direct2D and DirectWrite, plus screen capture.
//!
//! Layers, bottom up:
//! - [`gfx`], [`surface`], [`window`], [`text`], [`theme`], [`anim`]: device,
//!   swap chain, Win32 window, DirectWrite, Fluent tokens, motion.
//! - [`acrylic`], [`glow`], [`capture`], [`metrics`], [`clipboard`]: materials,
//!   effects, Desktop Duplication, measurements, clipboard and links.
//! - [`widget`] + [`host`]: input model, focus routing, the frame loop and
//!   offscreen rendering.
//! - [`tooltip`]: when tooltips show, how they look, and their popup window.
//! - [`widgets`]: buttons, text field, scroll view and the Markdown view.

pub mod acrylic;
pub mod anim;
pub mod brand;
pub mod capture;
pub mod clipboard;
pub mod gfx;
pub mod glow;
pub mod host;
pub mod metrics;
pub mod surface;
pub mod text;
pub mod theme;
pub mod tooltip;
pub mod widget;
pub mod widgets;
pub mod window;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::UI::WindowsAndMessaging::{
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
};

pub enum Wake {
    /// The swap chain can take a new frame: render now.
    Frame,
    /// Input, other messages or the timeout.
    Messages,
}

/// Sleeps until the next vsync slot (if `want_frame`), input or the timeout.
/// The waitable must only be waited on when we will render afterwards: it is
/// a semaphore, and consuming a signal without presenting would stall the chain.
pub fn wait(waitable: HANDLE, want_frame: bool, timeout_ms: u32) -> Wake {
    unsafe {
        let handles = [waitable];
        let r = MsgWaitForMultipleObjectsEx(
            if want_frame { Some(&handles) } else { None },
            timeout_ms,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        );
        if want_frame && r == WAIT_OBJECT_0 {
            Wake::Frame
        } else {
            Wake::Messages
        }
    }
}
