//! ONNX Runtime bootstrap shared by Silero VAD and Parakeet.
//!
//! `ort` allows exactly one environment per process lifetime: a second
//! `build()` fails even after the first environment was dropped, and `ort`
//! offers no way to look up an existing one. The assist process also runs
//! OCR (cts-ocr) on the same DLL, so the environment is created lazily once,
//! kept in a process-wide slot, and can be injected from outside:
//!
//! - [`OrtRuntime::Shared`] / [`share`]: use an environment another
//!   component created (e.g. cts-ocr). It is also stored in the slot, so
//!   every later [`OrtRuntime::Dll`] request in this crate reuses it.
//! - [`OrtRuntime::Dll`]: create it on first use (idempotent), for a process
//!   that only does speech.
//! - [`current`]: hand ours to another component.
//!
//! Everything about the environment lives in this module so it can move
//! into a shared crate unchanged.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;

use crate::error::SpeechError;

#[derive(Debug, Clone)]
pub enum OrtRuntime {
    /// Absolute path to `onnxruntime.dll`; loaded on first use. Absolute,
    /// because a plain `LoadLibrary("onnxruntime.dll")` may pick up the older
    /// Windows ML copy in System32.
    Dll(PathBuf),
    /// An environment created by the caller (e.g. shared with OCR).
    Shared(Environment),
}

impl OrtRuntime {
    pub fn environment(&self) -> Result<Environment, SpeechError> {
        match self {
            Self::Shared(env) => {
                share(env.clone());
                Ok(env.clone())
            }
            Self::Dll(path) => environment_from_dll(path),
        }
    }
}

impl From<Environment> for OrtRuntime {
    fn from(env: Environment) -> Self {
        Self::Shared(env)
    }
}

impl From<PathBuf> for OrtRuntime {
    fn from(path: PathBuf) -> Self {
        Self::Dll(path)
    }
}

/// A `Mutex` rather than a `OnceLock`: initialisation can fail and must be
/// retried on the next call (`OnceLock::get_or_try_init` is unstable).
static ENV: Mutex<Option<Environment>> = Mutex::new(None);

/// Registers an environment created elsewhere, so this crate never tries to
/// build its own. The first registered or created environment wins.
pub fn share(env: Environment) {
    let mut slot = ENV.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(env);
    }
}

/// The environment this crate created or was given, if any.
pub fn current() -> Option<Environment> {
    ENV.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Loads the DLL and creates the process-wide environment, or returns the
/// one created or shared earlier.
pub fn environment_from_dll(dll: &Path) -> Result<Environment, SpeechError> {
    let mut slot = ENV.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(env) = slot.as_ref() {
        return Ok(env.clone());
    }
    let missing = |detail: String| SpeechError::RuntimeMissing {
        path: dll.to_path_buf(),
        detail,
    };
    if !dll.is_file() {
        return Err(missing("Datei fehlt".into()));
    }
    let env = ort::init_from(dll)
        .map_err(|e| missing(e.to_string()))?
        .with_name("cts")
        .with_telemetry(false)
        .build()
        .map_err(|e| {
            // Another component built one without sharing it; `ort` cannot
            // hand it out, so the caller has to pass it in.
            SpeechError::Engine(format!(
                "ONNX-Runtime-Umgebung: {e} (bereits von einer anderen Komponente erstellt? Dann per \
                 OrtRuntime::Shared bzw. ort_env::share übergeben)"
            ))
        })?;
    *slot = Some(env.clone());
    Ok(env)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SessionOpts {
    pub intra_threads: usize,
    /// ORT's CPU arena keeps freed blocks for reuse. It saves a few
    /// allocations per run but holds on to the high-water mark, so for a
    /// short-lived, RAM-sensitive process it stays off.
    pub arena: bool,
}

impl SessionOpts {
    pub fn threads(intra_threads: usize) -> Self {
        Self {
            intra_threads,
            arena: false,
        }
    }
}

pub(crate) fn load_session(
    env: &Environment,
    model: &Path,
    opts: SessionOpts,
) -> Result<Session, SpeechError> {
    if !model.is_file() {
        return Err(SpeechError::ModelMissing(model.to_path_buf()));
    }
    build(env, model, opts).map_err(|e| SpeechError::Engine(format!("{}: {e}", model.display())))
}

fn build(env: &Environment, model: &Path, opts: SessionOpts) -> ort::Result<Session> {
    let cpu = ort::ep::CPU::default()
        .with_arena_allocator(opts.arena)
        .build();
    let mut b = Session::builder(env)?
        .with_execution_providers([cpu])?
        .with_optimization_level(GraphOptimizationLevel::All)?
        .with_intra_threads(opts.intra_threads)?
        .with_inter_threads(1)?
        // Spinning workers burn a core each between runs; the VAD runs every
        // 32 ms, so idle spinning would show up as constant CPU load.
        .with_intra_op_spinning(false)?
        .with_memory_pattern(opts.arena)?;
    b.commit_from_file(model)
}
