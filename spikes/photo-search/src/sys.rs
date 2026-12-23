//! Process memory, CPU time and power hints, as Task Manager reports them.

use serde::Serialize;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
    SetProcessInformation,
};

/// All values in MiB.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Mem {
    pub ws: f64,
    pub peak_ws: f64,
    /// Private bytes (commit charge).
    pub private: f64,
    pub peak_private: f64,
}

pub fn mem() -> Mem {
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: properly sized, writable struct; pseudo-handle is always valid.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb) };
    if ok == 0 {
        return Mem::default();
    }
    let mib = |v: usize| v as f64 / (1024.0 * 1024.0);
    Mem {
        ws: mib(c.WorkingSetSize),
        peak_ws: mib(c.PeakWorkingSetSize),
        private: mib(c.PrivateUsage),
        peak_private: mib(c.PeakPagefileUsage),
    }
}

/// User + kernel CPU time of the whole process in seconds.
pub fn cpu_seconds() -> f64 {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z, z, z, z);
    // SAFETY: four valid out-pointers, pseudo-handle.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 * 1e-7;
    t(k) + t(u)
}

/// (idle, total) CPU time of all cores in seconds since boot.
pub fn system_times() -> (f64, f64) {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (z, z, z);
    // SAFETY: three valid out-pointers.
    unsafe { windows_sys::Win32::System::Threading::GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 * 1e-7;
    // Kernel time includes idle time.
    (t(idle), t(kernel) + t(user))
}

/// Share of all cores used by other processes between two samples.
pub struct LoadProbe {
    sys: (f64, f64),
    own: f64,
}

impl LoadProbe {
    pub fn start() -> Self {
        Self { sys: system_times(), own: cpu_seconds() }
    }

    pub fn foreign(&self) -> f64 {
        let (idle, total) = system_times();
        let busy = (total - self.sys.1) - (idle - self.sys.0);
        let own = cpu_seconds() - self.own;
        let all = (total - self.sys.1).max(1e-9);
        ((busy - own) / all).max(0.0)
    }
}

/// `eco = true` asks Windows for EcoQoS (lower clocks), `false` opts out of it.
pub fn set_eco_qos(eco: bool) -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if eco { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
    };
    // SAFETY: pointer and size describe `state`, which outlives the call.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        ) != 0
    }
}
