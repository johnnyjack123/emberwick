//! ONNX Runtime bootstrap for Silero VAD and Parakeet.
//!
//! The environment itself comes from emberwick-ort, which OCR uses too, because
//! `ort` allows only one per process:
//!
//! - [`OrtRuntime::Dll`]: get the shared environment, creating it on first
//!   use.
//! - [`OrtRuntime::Shared`] / [`share`]: register one created elsewhere.
//! - [`current`]: the shared environment, if one exists.

use std::path::{Path, PathBuf};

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

/// The process-wide slot lives in emberwick-ort, shared with OCR.
pub use emberwick_ort::{current, share};

/// Loads the DLL and creates the process-wide environment, or returns the
/// one created or shared earlier (also by OCR).
pub fn environment_from_dll(dll: &Path) -> Result<Environment, SpeechError> {
    emberwick_ort::environment(dll).map_err(|e| SpeechError::RuntimeMissing { path: e.path, detail: e.detail })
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

/// A model file that ONNX Runtime or whisper.cpp opens itself: it must exist, and this
/// process must be allowed to read it ([`emberwick_core::files`]).
pub(crate) fn check_model(model: &Path) -> Result<(), SpeechError> {
    use emberwick_core::files;
    match files::check(files::Op::Read, model) {
        Ok(_) if files::is_file(model) => Ok(()),
        Ok(_) => Err(SpeechError::ModelMissing(model.to_path_buf())),
        Err(e) if e.is_not_found() => Err(SpeechError::ModelMissing(model.to_path_buf())),
        Err(e) => Err(SpeechError::Engine(e.to_string())),
    }
}

pub(crate) fn load_session(
    env: &Environment,
    model: &Path,
    opts: SessionOpts,
) -> Result<Session, SpeechError> {
    // ORT opens the file itself (`commit_from_file`, mapped instead of copied into RAM).
    check_model(model)?;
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
