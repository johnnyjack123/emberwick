//! The multithreaded COM apartment, kept for the whole process.

use std::sync::Once;

use windows::Win32::System::Com::CoIncrementMTAUsage;

/// Keeps the multithreaded apartment alive for the rest of the process, so
/// threads without an apartment of their own (the runtime's connection threads,
/// test threads) can use COM and WinRT objects through the implicit MTA.
///
/// Without it such a call works only while another thread happens to keep the
/// apartment alive. When the last thread leaves, COM tears the apartment down
/// and may unload in-process servers; a call in flight elsewhere, or an
/// activation factory the `windows` crate cached, then points into released
/// memory and the process crashes. Seen in the runtime, whose image decoding
/// joins and leaves the apartment on other threads; `emberwick-net` has the same
/// pattern (WIC joins and leaves on some threads while the shell's association
/// lookup runs on others without an apartment).
pub fn keep_mta() {
    static KEEP: Once = Once::new();
    KEEP.call_once(|| {
        // SAFETY: plain call; the cookie is never handed back on purpose.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}
