//! Process-wide settings and measurements.

use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    ProcessPowerThrottling, SetProcessInformation,
};
use windows::core::PWSTR;

/// EcoQoS ("efficiency mode"): Windows runs the process at low clock speed. Right for
/// the daemon, which only waits. Measured: children do not inherit it and spawning a
/// worker still takes only 2-7 ms; workers opt out explicitly anyway.
pub fn set_eco_qos(enabled: bool) -> windows::core::Result<()> {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enabled {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    // SAFETY: `state` is a valid PROCESS_POWER_THROTTLING_STATE of the given size.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
}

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

pub fn memory() -> Option<Memory> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with PROCESS_MEMORY_COUNTERS and `cb` says which one it is.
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

/// Full name of the sparse package, if Windows gave this process package identity.
pub fn package_full_name() -> Option<String> {
    let mut len = 0u32;
    // SAFETY: the first call only reports the required length.
    let _ = unsafe { GetCurrentPackageFullName(&mut len, None) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds `len` characters.
    let rc = unsafe { GetCurrentPackageFullName(&mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    rc.is_ok()
        .then(|| String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize]))
}
