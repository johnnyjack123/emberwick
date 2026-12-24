//! Small Win32 helpers shared by the modules.

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Keeps COM initialized for the current thread while alive.
pub struct ComGuard {
    owns: bool,
}

impl ComGuard {
    pub fn init() -> windows::core::Result<ComGuard> {
        // Leaving must not tear the apartment down under another thread.
        emberwick_core::com::keep_mta();
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            // Thread is already STA (e.g. a UI thread). WIC works there too,
            // and the other owner is responsible for uninitializing.
            return Ok(ComGuard { owns: false });
        }
        hr.ok()?;
        Ok(ComGuard { owns: true })
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owns {
            unsafe { CoUninitialize() };
        }
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    let status = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(status.is_ok(), "BCryptGenRandom failed: {status:?}");
    b
}

pub fn random_hex<const N: usize>() -> String {
    random_bytes::<N>().iter().map(|b| format!("{b:02x}")).collect()
}
