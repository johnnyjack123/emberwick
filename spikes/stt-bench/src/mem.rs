//! Process memory counters (working set and private bytes) via psapi.
//!
//! The OS keeps lifetime peaks, which cannot tell "peak while loading" apart
//! from "peak while decoding". [`PeakSampler`] polls the *current* values on a
//! background thread so a single phase can be measured in isolation.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct MemSnapshot {
    pub working_set_mb: f64,
    pub peak_working_set_mb: f64,
    /// Committed private memory: what the process really costs the system.
    pub private_mb: f64,
    /// Lifetime peak of committed private memory (`PeakPagefileUsage`).
    pub peak_private_mb: f64,
}

const MB: f64 = 1024.0 * 1024.0;

pub fn snapshot() -> MemSnapshot {
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the EX struct starts with the plain struct; psapi checks `cb`.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    if ok == 0 {
        return MemSnapshot::default();
    }
    MemSnapshot {
        working_set_mb: c.WorkingSetSize as f64 / MB,
        peak_working_set_mb: c.PeakWorkingSetSize as f64 / MB,
        private_mb: c.PrivateUsage as f64 / MB,
        peak_private_mb: c.PeakPagefileUsage as f64 / MB,
    }
}

/// Max of current working set / private bytes observed during a phase.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct PhasePeak {
    pub working_set_mb: f64,
    pub private_mb: f64,
}

pub struct PeakSampler {
    stop: Arc<AtomicBool>,
    ws: Arc<AtomicU64>,
    private: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl PeakSampler {
    /// 5 ms is short enough to catch the transient compute buffers of a
    /// single decode (they live for tens of milliseconds at least).
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let ws = Arc::new(AtomicU64::new(0));
        let private = Arc::new(AtomicU64::new(0));
        let (s, w, p) = (stop.clone(), ws.clone(), private.clone());
        let handle = std::thread::spawn(move || loop {
            let snap = snapshot();
            w.fetch_max((snap.working_set_mb * MB) as u64, Ordering::Relaxed);
            p.fetch_max((snap.private_mb * MB) as u64, Ordering::Relaxed);
            if s.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        });
        Self { stop, ws, private, handle: Some(handle) }
    }

    pub fn finish(mut self) -> PhasePeak {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        PhasePeak {
            working_set_mb: self.ws.load(Ordering::Relaxed) as f64 / MB,
            private_mb: self.private.load(Ordering::Relaxed) as f64 / MB,
        }
    }
}
