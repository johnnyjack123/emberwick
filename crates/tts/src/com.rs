//! COM apartments for WinRT (voices) and WASAPI.

use std::marker::PhantomData;

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// WinRT calls on threads without an apartment of their own need the MTA alive.
pub(crate) use emberwick_core::com::keep_mta;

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
