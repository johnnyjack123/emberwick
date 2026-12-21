//! Process power/QoS hints.
//!
//! Windows 11 decides per process whether it may run under EcoQoS (lower
//! clocks, efficiency-first scheduling). Console children without a foreground
//! window are candidates, and on Snapdragon X the effect shows up as erratic
//! timings. The OCR worker runs because the user is waiting on it, so it states
//! that explicitly instead of relying on the heuristic.

use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
};

/// Opts the whole process (all current and future threads, including ORT's
/// pools) out of execution-speed throttling. Returns false if Windows refused.
pub fn opt_out_of_power_throttling() -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        // Control the bit and set it to 0 = "never throttle"; leaving the
        // bit out of ControlMask would hand the decision back to Windows.
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: valid pseudo-handle; the pointer and size describe `state`,
    // which outlives the call.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        ) != 0
    }
}
