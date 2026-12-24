//! COM apartments for WinRT (voices) and WASAPI.

use std::marker::PhantomData;
use std::sync::Once;

use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize,
};

/// Keeps the multithreaded apartment alive for the rest of the process, so
/// threads without an apartment of their own (the runtime's connection
/// threads, test threads) can call WinRT.
///
/// Without it such a call works only while another thread happens to keep the
/// apartment alive. The `windows` crate caches activation factories, so once
/// that thread left, the next call went through a released factory and the
/// process crashed (seen in the runtime, whose image decoding joins and leaves
/// the apartment on other threads).
pub(crate) fn keep_mta() {
    static KEEP: Once = Once::new();
    KEEP.call_once(|| {
        // SAFETY: plain call; the cookie is never handed back on purpose.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// Puts the calling thread into the multithreaded apartment while it lives.
pub(crate) struct Apartment {
    joined: bool,
    /// Leaving has to happen on the thread that joined.
    _thread: PhantomData<*const ()>,
}

impl Apartment {
    pub(crate) fn join() -> Self {
        // SAFETY: plain call, balanced in `drop` when it succeeded (S_OK or
        // S_FALSE). A thread in a single-threaded apartment gets
        // RPC_E_CHANGED_MODE and stays where it is.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            joined: hr.is_ok(),
            _thread: PhantomData,
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.joined {
            // SAFETY: balances the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}
