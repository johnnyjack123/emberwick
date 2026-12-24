//! Power source and the efficiency mode for background work.
//!
//! Building an index costs minutes of CPU; it only runs on mains power, in EcoQoS
//! (Windows schedules the process on efficiency cores at low clocks). EcoQoS is a
//! process setting, because ONNX Runtime creates its worker threads itself, so a
//! request somebody waits for (OCR, dictation, a search) lifts it while it runs.

use std::sync::{Mutex, PoisonError};

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    ProcessPowerThrottling, SetProcessInformation, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    THREAD_MODE_BACKGROUND_END,
};

use emberwick_core::warn;

/// Whether the machine runs on mains power. A trait so tests can unplug it.
pub trait Power: Send + Sync {
    fn on_ac(&self) -> bool;
}

/// What Windows reports.
pub struct SystemPower;

impl Power for SystemPower {
    fn on_ac(&self) -> bool {
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: plain query into a local struct.
        if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
            return true;
        }
        // 0 = battery, 1 = mains, 255 = unknown (desktops without a battery).
        status.ACLineStatus != 0
    }
}

/// `ac` or `battery`: act as if, whatever the machine says. For tests, which
/// cannot choose how the machine they run on is powered.
pub const ENV_POWER: &str = "EMBERWICK_POWER";

struct Fixed(bool);

impl Power for Fixed {
    fn on_ac(&self) -> bool {
        self.0
    }
}

/// What Windows reports, unless [`ENV_POWER`] says otherwise.
pub fn from_env() -> Box<dyn Power> {
    match std::env::var(ENV_POWER).as_deref() {
        Ok("ac") => Box::new(Fixed(true)),
        Ok("battery") => Box::new(Fixed(false)),
        _ => Box::new(SystemPower),
    }
}

/// Process-wide EcoQoS while background work runs and nothing interactive does.
#[derive(Default)]
pub struct Eco {
    state: Mutex<EcoState>,
}

#[derive(Default)]
struct EcoState {
    background: usize,
    interactive: usize,
    applied: bool,
}

/// Holds its kind of work as running; dropping it ends it.
pub struct EcoGuard<'a> {
    eco: &'a Eco,
    background: bool,
}

impl Eco {
    pub fn background(&self) -> EcoGuard<'_> {
        self.change(|s| s.background += 1);
        EcoGuard {
            eco: self,
            background: true,
        }
    }

    pub fn interactive(&self) -> EcoGuard<'_> {
        self.change(|s| s.interactive += 1);
        EcoGuard {
            eco: self,
            background: false,
        }
    }

    pub fn is_on(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .applied
    }

    fn change(&self, f: impl FnOnce(&mut EcoState)) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut s);
        let want = s.background > 0 && s.interactive == 0;
        if want != s.applied {
            set_eco_qos(want);
            s.applied = want;
        }
    }
}

impl Drop for EcoGuard<'_> {
    fn drop(&mut self) {
        let background = self.background;
        self.eco.change(|s| {
            if background {
                s.background -= 1;
            } else {
                s.interactive -= 1;
            }
        });
    }
}

fn set_eco_qos(on: bool) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if on {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    // SAFETY: the struct lives for the call and its size is passed along.
    let result = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if let Err(e) = result {
        warn!("EcoQoS {}: {e}", if on { "an" } else { "aus" });
    }
}

/// Low CPU and I/O priority for the calling thread until dropped (reading notes,
/// the thread's share of the model runs).
pub struct BackgroundThread;

impl BackgroundThread {
    pub fn begin() -> Self {
        // SAFETY: pseudo handle of the calling thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        BackgroundThread
    }
}

impl Drop for BackgroundThread {
    fn drop(&mut self) {
        // SAFETY: as in `begin`, on the same thread (the guard is not Send).
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A power source the test plugs in and out.
    pub struct FakePower(pub AtomicBool);

    impl FakePower {
        pub fn new(on_ac: bool) -> Self {
            Self(AtomicBool::new(on_ac))
        }
        pub fn set(&self, on_ac: bool) {
            self.0.store(on_ac, Ordering::SeqCst);
        }
    }

    impl Power for FakePower {
        fn on_ac(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn interactive_work_lifts_eco_qos() {
        let eco = Eco::default();
        assert!(!eco.is_on());
        let bg = eco.background();
        assert!(eco.is_on());
        {
            let _search = eco.interactive();
            assert!(!eco.is_on(), "a search runs at full speed");
        }
        assert!(eco.is_on(), "back to efficiency after it");
        drop(bg);
        assert!(!eco.is_on());
        let _t = BackgroundThread::begin();
        // Either answer is fine; the call must not fail on this machine.
        let _ = SystemPower.on_ac();
    }
}
