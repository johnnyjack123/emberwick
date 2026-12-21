//! Process memory counters, as Task Manager and Process Explorer report them.

use serde::Serialize;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// All values in MiB.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct MemSnapshot {
    pub working_set: f64,
    pub peak_working_set: f64,
    /// Private bytes (commit charge); what actually costs RAM/pagefile.
    pub private: f64,
    /// Peak private bytes over the process lifetime (`PeakPagefileUsage`).
    pub peak_private: f64,
}

pub fn snapshot() -> MemSnapshot {
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: `c` is a properly sized, writable counters struct and the
    // pseudo-handle from GetCurrentProcess is always valid.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb) };
    if ok == 0 {
        return MemSnapshot::default();
    }
    let mib = |v: usize| v as f64 / (1024.0 * 1024.0);
    MemSnapshot {
        working_set: mib(c.WorkingSetSize),
        peak_working_set: mib(c.PeakWorkingSetSize),
        private: mib(c.PrivateUsage),
        peak_private: mib(c.PeakPagefileUsage),
    }
}
