//! ONNX Runtime session setup shared by all models (same options as embed-bench).

use std::path::Path;

use anyhow::Result;
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;

pub fn env(dll: &Path) -> Result<Environment> {
    let env = ort::init_from(dll)
        .map_err(|e| anyhow::anyhow!("{}: {e}", dll.display()))?
        .with_name("photo-search")
        .with_telemetry(false)
        .build()?;
    Ok(env)
}

fn build(env: &Environment, model: &Path, threads: usize) -> ort::Result<Session> {
    let cpu = ort::ep::CPU::default().with_arena_allocator(true).build();
    // Spinning workers burn cores between runs; an indexer mostly waits on I/O and decoding.
    Session::builder(env)?
        .with_execution_providers([cpu])?
        .with_optimization_level(GraphOptimizationLevel::All)?
        .with_intra_threads(threads)?
        .with_inter_threads(1)?
        .with_intra_op_spinning(false)?
        .with_memory_pattern(false)?
        .commit_from_file(model)
}

pub fn session(env: &Environment, model: &Path, threads: usize) -> Result<Session> {
    build(env, model, threads).map_err(|e| anyhow::anyhow!("loading {}: {e}", model.display()))
}

pub fn describe(s: &Session) -> String {
    let ins: Vec<String> = s.inputs().iter().map(|i| format!("{}: {:?}", i.name(), i.dtype())).collect();
    let outs: Vec<String> = s.outputs().iter().map(|o| format!("{}: {:?}", o.name(), o.dtype())).collect();
    format!("inputs {ins:?}\noutputs {outs:?}")
}

pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Independent lanes let LLVM vectorise without reassociating a single sum.
    let mut acc = [0f32; 16];
    let chunks = a.len() / 16;
    for c in 0..chunks {
        let (x, y) = (&a[c * 16..c * 16 + 16], &b[c * 16..c * 16 + 16]);
        for k in 0..16 {
            acc[k] += x[k] * y[k];
        }
    }
    let mut s: f32 = acc.iter().sum();
    for k in chunks * 16..a.len() {
        s += a[k] * b[k];
    }
    s
}

/// Rows of an `[n, d]` f32 output, L2-normalised.
pub fn rows(data: &[f32], d: usize) -> Vec<Vec<f32>> {
    data.chunks(d)
        .map(|r| {
            let mut v = r.to_vec();
            normalize(&mut v);
            v
        })
        .collect()
}
