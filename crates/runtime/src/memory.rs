//! Memory of the runtime process, for `runtime.status` and the log.

use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::GetCurrentProcess;

#[derive(Clone, Copy, Debug)]
pub struct Memory {
    pub private_bytes: usize,
    pub working_set: usize,
    pub peak_working_set: usize,
}

impl std::fmt::Display for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
        write!(
            f,
            "private bytes {:.2} MB, working set {:.2} MB (Spitze {:.2} MB)",
            mb(self.private_bytes),
            mb(self.working_set),
            mb(self.peak_working_set)
        )
    }
}

pub fn current() -> Option<Memory> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with the plain one and `cb` tells psapi which
    // one it got.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            counters.cb,
        )
    };
    ok.as_bool().then_some(Memory {
        private_bytes: counters.PrivateUsage,
        working_set: counters.WorkingSetSize,
        peak_working_set: counters.PeakWorkingSetSize,
    })
}
