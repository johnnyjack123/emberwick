//! Process memory counters, for logging and the examples.

use windows::Win32::System::Memory::{GetProcessHeap, HEAP_NONE, HeapCompact};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::GetCurrentProcess;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemoryUsage {
    /// Physically resident (what Task Manager shows as memory).
    pub working_set_mb: f64,
    pub peak_working_set_mb: f64,
    /// Committed private memory (counts against the commit limit).
    pub private_mb: f64,
}

const MB: f64 = 1024.0 * 1024.0;

pub fn memory_usage() -> MemoryUsage {
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with the plain one and `cb` tells psapi
    // which one it got.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    if ok.is_err() {
        return MemoryUsage::default();
    }
    MemoryUsage {
        working_set_mb: c.WorkingSetSize as f64 / MB,
        peak_working_set_mb: c.PeakWorkingSetSize as f64 / MB,
        private_mb: c.PrivateUsage as f64 / MB,
    }
}

/// Returns freed heap blocks to the OS. Unloading a model frees hundreds of
/// MB in medium-sized blocks that the heap otherwise keeps committed
/// (measured after Parakeet: 60 MB private before, 35 MB after).
pub fn compact_heap() {
    // SAFETY: the process heap is serialised, so this is safe while other
    // threads allocate.
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            HeapCompact(heap, HEAP_NONE);
        }
    }
}
