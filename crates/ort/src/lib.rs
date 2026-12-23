//! The one ONNX Runtime environment of a process, shared by OCR and speech.
//!
//! `ort` allows exactly one environment per process lifetime: a second
//! `build()` fails even after the first environment was dropped, and `ort`
//! offers no public way to look up an existing one. The assist worker runs
//! OCR and speech recognition side by side, so both crates get their
//! environment from here instead of creating their own.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

pub use ort;
use ort::environment::Environment;

/// A `Mutex` rather than a `OnceLock`: initialisation can fail (missing DLL)
/// and must be retried on the next call; `OnceLock::get_or_try_init` is
/// unstable.
static ENV: Mutex<Option<Environment>> = Mutex::new(None);

/// Why the runtime could not be started. `Display` is German because the
/// message ends up in the UI.
#[derive(Debug, Clone)]
pub struct InitError {
    pub path: PathBuf,
    pub detail: String,
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ONNX Runtime konnte nicht geladen werden ({}): {}", self.path.display(), self.detail)
    }
}

impl std::error::Error for InitError {}

/// Returns the process-wide environment, loading `dll` and creating it on
/// the first call.
///
/// `dll` must be an absolute path: a plain `LoadLibrary("onnxruntime.dll")`
/// may pick up the older Windows ML copy in System32.
pub fn environment(dll: &Path) -> Result<Environment, InitError> {
    let mut slot = ENV.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(env) = slot.as_ref() {
        return Ok(env.clone());
    }
    let fail = |detail: String| InitError { path: dll.to_path_buf(), detail };
    // LoadLibrary opens the DLL itself; it gets only a path the guard allows to read.
    check_file(dll).map_err(fail)?;
    let env = ort::init_from(dll)
        .map_err(|e| fail(e.to_string()))?
        .with_name("shared")
        .with_telemetry(false)
        .build()
        .map_err(|e| fail(e.to_string()))?;
    *slot = Some(env.clone());
    Ok(env)
}

/// Checks a file before ONNX Runtime opens it itself (the DLL, `commit_from_file`): the
/// library gets only paths this process may read ([`emberwick_core::files`]). `Err` is
/// the reason.
pub fn check_file(path: &Path) -> Result<(), String> {
    use emberwick_core::files;
    match files::check(files::Op::Read, path) {
        Ok(_) if files::is_file(path) => Ok(()),
        Ok(_) => Err("Datei nicht gefunden".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Registers an environment created elsewhere (e.g. by a test harness), so
/// [`environment`] never tries to build a second one. The first registered
/// or created environment wins.
pub fn share(env: Environment) {
    let mut slot = ENV.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(env);
    }
}

/// The environment created or registered so far, if any.
pub fn current() -> Option<Environment> {
    ENV.lock().unwrap_or_else(PoisonError::into_inner).clone()
}
