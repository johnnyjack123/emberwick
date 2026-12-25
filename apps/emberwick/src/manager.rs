//! The way from a worker into the runtime manager: a module that is turned off there
//! is turned on there, never in the worker (`docs/ui-plan.md`, B9).

use emberwick_core::{info, warn};
use emberwick_models::modules::OffHint;
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

/// Opens the runtime manager at the page of the module the hint is about.
pub fn open(hint: &OffHint) -> std::io::Result<()> {
    let args = hint.manager_args();
    match emberwick_runtime_client::spawn_manager(&args) {
        Ok(pid) => {
            // The screen search starts it once its own window is gone; the click that
            // asked for it is still the last input, so its window may come to the front.
            // SAFETY: plain call with a process id.
            let _ = unsafe { AllowSetForegroundWindow(pid) };
            info!("Laufzeit-Verwaltung geöffnet ({args}, PID {pid})");
            Ok(())
        }
        Err(e) => {
            warn!("Laufzeit-Verwaltung nicht gestartet ({args}): {e}");
            Err(e)
        }
    }
}
