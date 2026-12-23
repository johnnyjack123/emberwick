//! ONNX Runtime bootstrap, set up the way the app's `emberwick-ort` does it.
//!
//! `load-dynamic` with an absolute path: Windows ships an older
//! `onnxruntime.dll` in System32 (Windows ML) that a plain `LoadLibrary`
//! could pick up instead.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow};
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;

static ENV: OnceLock<Environment> = OnceLock::new();

/// `ORT_DYLIB_PATH` wins; otherwise the main checkout's `third_party/`
/// (a git worktree has no `third_party/`, so set the variable there).
pub fn default_dylib_path() -> PathBuf {
    if let Ok(p) = std::env::var("ORT_DYLIB_PATH") {
        return PathBuf::from(p);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll")
}

pub fn environment() -> Result<&'static Environment> {
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let path = default_dylib_path();
    let path = path.canonicalize().with_context(|| format!("onnxruntime.dll not found at {}", path.display()))?;
    let env = ort::init_from(&path)
        .map_err(|e| anyhow!("loading {}: {e}", path.display()))?
        .with_name("wakeword")
        .with_telemetry(false)
        .build()
        .map_err(|e| anyhow!("creating ORT environment: {e}"))?;
    Ok(ENV.get_or_init(|| env))
}

#[derive(Debug, Clone, Copy)]
pub struct SessionOpts {
    pub intra_threads: usize,
    /// ORT's arena keeps the high-water mark; a resident listener wants the
    /// smallest steady footprint, so it is off unless measured otherwise.
    pub arena: bool,
}

impl Default for SessionOpts {
    fn default() -> Self {
        // One thread: the wake-word models are tiny, and a thread pool would
        // add a hand-off per 80 ms chunk plus idle worker threads.
        Self { intra_threads: 1, arena: false }
    }
}

pub fn load_session(model: &Path, opts: SessionOpts) -> Result<Session> {
    let env = environment()?;
    build(env, model, opts).map_err(|e| anyhow!("loading {}: {e}", model.display()))
}

fn build(env: &Environment, model: &Path, opts: SessionOpts) -> ort::Result<Session> {
    let cpu = ort::ep::CPU::default().with_arena_allocator(opts.arena).build();
    // Constant folding can turn int8 weights back into fp32 copies; the
    // level is overridable to measure that.
    let level = match std::env::var("WAKEWORD_OPT").as_deref() {
        Ok("disable") => GraphOptimizationLevel::Disable,
        Ok("basic") => GraphOptimizationLevel::Level1,
        Ok("extended") => GraphOptimizationLevel::Level2,
        _ => GraphOptimizationLevel::All,
    };
    let mut b = Session::builder(env)?
        .with_execution_providers([cpu])?
        .with_optimization_level(level)?
        .with_intra_threads(opts.intra_threads)?
        .with_inter_threads(1)?
        // Spinning workers would burn CPU between the 80 ms chunks.
        .with_intra_op_spinning(false)?
        .with_memory_pattern(opts.arena)?;
    // Prepacking keeps a second, kernel-friendly copy of the int8 weights;
    // switchable to weigh RAM against speed for the bigger ASR models.
    if std::env::var("WAKEWORD_PREPACK").as_deref() == Ok("0") {
        b = b.with_prepacking(false)?;
    }
    b.commit_from_file(model)
}

/// IO signature and custom metadata, for the `inspect` command.
pub fn describe(session: &Session) -> String {
    let mut s = String::new();
    for i in session.inputs() {
        s.push_str(&format!("  in  {:<28} {}\n", i.name(), i.dtype()));
    }
    for o in session.outputs() {
        s.push_str(&format!("  out {:<28} {}\n", o.name(), o.dtype()));
    }
    if let Ok(meta) = session.metadata() {
        if let Ok(keys) = meta.custom_keys() {
            for k in keys {
                let v = meta.custom(&k).unwrap_or_default();
                let v = if v.len() > 120 { format!("{}…", &v[..120]) } else { v };
                s.push_str(&format!("  meta {k} = {v}\n"));
            }
        }
    }
    s
}

/// Reads a custom metadata value (sherpa-onnx exports carry their
/// hyper-parameters there).
pub fn meta(session: &Session, key: &str) -> Option<String> {
    session.metadata().ok().and_then(|m| m.custom(key))
}
