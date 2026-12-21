//! ONNX Runtime bootstrap shared by Silero VAD and Parakeet.
//!
//! We use `ort`'s `load-dynamic` mode: the DLL is only mapped when the
//! assistant process actually needs it, and we pass an absolute path because
//! Windows ships its own (older) `onnxruntime.dll` in System32 for Windows ML,
//! which a plain `LoadLibrary("onnxruntime.dll")` could pick up instead.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;

static ENV: OnceLock<Environment> = OnceLock::new();

/// Default location inside the repo; `ORT_DYLIB_PATH` overrides it.
pub fn default_dylib_path() -> PathBuf {
    if let Ok(p) = std::env::var("ORT_DYLIB_PATH") {
        return PathBuf::from(p);
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll")
}

pub fn environment() -> Result<&'static Environment> {
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let path = default_dylib_path();
    let path = path.canonicalize().with_context(|| format!("onnxruntime.dll not found at {}", path.display()))?;
    let env = ort::init_from(&path)
        .map_err(|e| anyhow!("loading {}: {e}", path.display()))?
        .with_name("stt-bench")
        .with_telemetry(false)
        .build()
        .map_err(|e| anyhow!("creating ORT environment: {e}"))?;
    Ok(ENV.get_or_init(|| env))
}

#[derive(Debug, Clone, Copy)]
pub struct SessionOpts {
    pub intra_threads: usize,
    /// ORT's CPU arena keeps freed blocks for reuse. It saves a few
    /// allocations per run but holds on to the high-water mark, so for a
    /// short-lived, RAM-sensitive process it is off by default.
    pub arena: bool,
}

impl Default for SessionOpts {
    fn default() -> Self {
        Self { intra_threads: 4, arena: false }
    }
}

pub fn load_session(model: &Path, opts: SessionOpts) -> Result<Session> {
    let env = environment()?;
    build(env, model, opts).map_err(|e| anyhow!("loading {}: {e}", model.display()))
}

fn build(env: &Environment, model: &Path, opts: SessionOpts) -> ort::Result<Session> {
    let cpu = ort::ep::CPU::default().with_arena_allocator(opts.arena).build();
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

/// Human-readable IO signature, used by the `inspect` command.
pub fn describe(session: &Session) -> String {
    let mut s = String::new();
    for i in session.inputs() {
        s.push_str(&format!("  in  {:<22} {}\n", i.name(), i.dtype()));
    }
    for o in session.outputs() {
        s.push_str(&format!("  out {:<22} {}\n", o.name(), o.dtype()));
    }
    s
}
