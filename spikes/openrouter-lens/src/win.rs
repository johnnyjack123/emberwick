//! Small Win32 helpers shared by the modules and the CLI.

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;

/// Keeps COM initialized for the current thread while alive.
pub struct ComGuard {
    owns: bool,
}

impl ComGuard {
    pub fn init() -> windows::core::Result<ComGuard> {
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

#[derive(Debug, Clone, Copy)]
pub struct MemInfo {
    pub working_set: usize,
    pub peak_working_set: usize,
    /// Private committed bytes ("Private Bytes" in Process Explorer).
    pub private_bytes: usize,
    /// Peak private commit (`PeakPagefileUsage`).
    pub peak_private_bytes: usize,
}

pub fn mem_info() -> Option<MemInfo> {
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb).ok()?;
    }
    Some(MemInfo {
        working_set: c.WorkingSetSize,
        peak_working_set: c.PeakWorkingSetSize,
        private_bytes: c.PrivateUsage,
        peak_private_bytes: c.PeakPagefileUsage,
    })
}

impl std::fmt::Display for MemInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
        write!(
            f,
            "working set {:.1} MB (peak {:.1} MB), private {:.1} MB (peak {:.1} MB)",
            mb(self.working_set),
            mb(self.peak_working_set),
            mb(self.private_bytes),
            mb(self.peak_private_bytes)
        )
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

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
