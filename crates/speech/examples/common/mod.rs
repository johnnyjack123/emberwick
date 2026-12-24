//! Shared bits of the dictation examples: arguments, engine choice, RAM
//! sampling and output formatting.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emberwick_speech::diag::{MemoryUsage, memory_usage};
use emberwick_speech::paths::dev;
use emberwick_speech::{EngineChoice, EngineKind, OrtRuntime};

pub struct Args {
    kv: HashMap<String, String>,
    flags: Vec<String>,
    pub positional: Vec<String>,
}

impl Args {
    pub fn parse() -> Self {
        // Models, ONNX Runtime and test data readable; files named here get grants.
        emberwick_core::files::init_for_tests();
        let mut kv = HashMap::new();
        let mut flags = Vec::new();
        let mut positional = Vec::new();
        let mut it = std::env::args().skip(1).peekable();
        while let Some(a) = it.next() {
            if let Some(key) = a.strip_prefix("--") {
                match it.peek() {
                    Some(v) if !v.starts_with("--") => {
                        kv.insert(key.to_string(), it.next().unwrap_or_default());
                    }
                    _ => flags.push(key.to_string()),
                }
            } else {
                positional.push(a);
            }
        }
        Self {
            kv,
            flags,
            positional,
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.kv.get(key).map(String::as_str)
    }

    pub fn num(&self, key: &str, default: u64) -> u64 {
        self.get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.flags.iter().any(|f| f == key)
    }
}

/// `--engine parakeet|whisper`, `--threads N`, `--whisper-model small-q8_0`.
pub fn engine_choice(args: &Args) -> Result<EngineChoice, emberwick_speech::SpeechError> {
    let kind = EngineKind::from_id(args.get("engine").unwrap_or("parakeet"))?;
    let models = dev::model_paths();
    let mut choice = EngineChoice::recommended(kind, &models);
    match &mut choice {
        EngineChoice::Parakeet { threads, .. } => {
            *threads = args.num("threads", *threads as u64) as usize
        }
        EngineChoice::Whisper { model, threads, .. } => {
            *threads = args.num("threads", *threads as u64) as usize;
            if let Some(name) = args.get("whisper-model") {
                *model = models.whisper_model(name);
            }
        }
        EngineChoice::Custom { .. } => {}
    }
    Ok(choice)
}

pub fn ort_runtime() -> OrtRuntime {
    OrtRuntime::Dll(dev::ort_dll())
}

/// Polls the process counters every 5 ms; the OS keeps only lifetime peaks,
/// which cannot separate "while dictating" from "after unloading".
pub struct PeakSampler {
    stop: Arc<AtomicBool>,
    ws: Arc<AtomicU64>,
    private: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl PeakSampler {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let ws = Arc::new(AtomicU64::new(0));
        let private = Arc::new(AtomicU64::new(0));
        let (s, w, p) = (stop.clone(), ws.clone(), private.clone());
        let handle = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let m = memory_usage();
                w.fetch_max(m.working_set_mb as u64, Ordering::Relaxed);
                p.fetch_max(m.private_mb as u64, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Self {
            stop,
            ws,
            private,
            handle: Some(handle),
        }
    }

    /// (working set, private) maxima in MB.
    pub fn finish(mut self) -> (u64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        (
            self.ws.load(Ordering::Relaxed),
            self.private.load(Ordering::Relaxed),
        )
    }
}

pub fn fmt_mem(m: MemoryUsage) -> String {
    format!(
        "Working Set {:>6.0} MB, privat {:>6.0} MB",
        m.working_set_mb, m.private_mb
    )
}

pub fn stamp(start: Instant) -> String {
    format!("[{:>6.2} s]", start.elapsed().as_secs_f64())
}

pub fn level_bar(level: f32) -> String {
    let n = (level.clamp(0.0, 1.0) * 10.0).round() as usize;
    format!("{}{}", "█".repeat(n), "·".repeat(10 - n))
}

pub fn median(v: &mut [u32]) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[v.len() / 2]
}
