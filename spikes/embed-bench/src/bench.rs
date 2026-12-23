//! Speed and memory of one model with one thread count (one process per run,
//! so memory numbers start from a clean process).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;

use crate::data::{self, Doc};
use crate::embed::{self, Embedder, RunOpts};
use crate::sys::{self, Mem};

/// Samples private bytes and working set every 10 ms and keeps the maximum
/// since the last `reset`, so each phase gets its own peak.
pub struct Sampler {
    stop: Arc<AtomicBool>,
    private: Arc<AtomicU64>,
    ws: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Sampler {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let private = Arc::new(AtomicU64::new(0));
        let ws = Arc::new(AtomicU64::new(0));
        let (s, p, w) = (stop.clone(), private.clone(), ws.clone());
        let handle = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let m = sys::mem();
                p.fetch_max((m.private * 1024.0) as u64, Ordering::Relaxed);
                w.fetch_max((m.ws * 1024.0) as u64, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Self { stop, private, ws, handle: Some(handle) }
    }

    /// (peak private, peak working set) in MiB since the last reset.
    pub fn take(&self) -> (f64, f64) {
        let m = sys::mem();
        let p = self.private.swap((m.private * 1024.0) as u64, Ordering::Relaxed) as f64 / 1024.0;
        let w = self.ws.swap((m.ws * 1024.0) as u64, Ordering::Relaxed) as f64 / 1024.0;
        (p.max(m.private), w.max(m.ws))
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[derive(Serialize)]
struct BatchRun {
    length: String,
    batch: usize,
    chunks: usize,
    avg_tokens: f64,
    secs: f64,
    chunks_per_sec: f64,
    tokens_per_sec: f64,
    cpu_secs_per_chunk: f64,
    peak_private: f64,
    peak_ws: f64,
    /// Share of all cores busy with other processes during the run.
    foreign_load: f64,
}

#[derive(Serialize)]
struct BenchResult {
    model: &'static str,
    onnx: &'static str,
    threads: usize,
    eco: bool,
    arena: bool,
    disk_mib: f64,
    dim: usize,
    mem_start: Mem,
    mem_after_env: Mem,
    mem_after_load: Mem,
    load_secs_tokenizer: f64,
    load_secs_session: f64,
    first_query_ms: f64,
    query_ms_median: f64,
    query_ms_p90: f64,
    query_tokens: usize,
    runs: Vec<BatchRun>,
    mem_end: Mem,
}

/// Fixed text chunks so every model gets the same text (token counts differ by tokenizer).
pub fn text_chunks(corpus: &[Doc], min_chars: usize, max_chars: usize, n: usize) -> Vec<String> {
    corpus.iter().filter_map(|d| data::cut_sentence(&d.text, min_chars, max_chars)).take(n).collect()
}

pub const QUERIES: &[&str] = &[
    "Wie funktioniert ein seilloser Aufzug?",
    "Wann wurde die Hanse gegründet?",
    "Rezept für Kartoffelsuppe mit Speck",
    "what did we decide about the backup strategy",
];

pub fn run(args: &crate::Args) -> Result<()> {
    let spec = embed::spec(args.str_or("model", "e5-small"))?;
    let threads: usize = args.num("threads", 2)?;
    let batches: Vec<usize> = args.list("batch", "1,8,32")?;
    let n_chunks: usize = args.num("chunks", 48)?;
    let eco = args.get("eco") == Some("1");
    let arena = args.num::<u8>("arena", 1)? == 1;

    let corpus: Vec<Doc> = data::jsonl(&args.testdata().join("corpus_de.jsonl"))?;
    let lengths = [
        ("~250", text_chunks(&corpus, 850, 1100, n_chunks)),
        ("~400", text_chunks(&corpus[400..], 1450, 1750, n_chunks)),
    ];

    let sampler = Sampler::start();
    let mem_start = sys::mem();
    let env = embed::ort_env(&args.ort())?;
    let mem_after_env = sys::mem();
    let mut e = Embedder::load(&env, &args.models(), spec, RunOpts { threads, arena })?;
    let mem_after_load = sys::mem();
    sampler.take();

    // Query latency: tokenize + run, batch of one, as a search request would.
    let t = Instant::now();
    let first = e.embed_texts(&[spec.query_text(QUERIES[0])], 1)?;
    let first_query_ms = t.elapsed().as_secs_f64() * 1e3;
    let _ = first;
    let mut lat = Vec::new();
    let mut qtokens = 0;
    for i in 0..24 {
        let q = spec.query_text(QUERIES[i % QUERIES.len()]);
        let t = Instant::now();
        let ids = e.tok.encode(&q)?;
        qtokens = qtokens.max(ids.len());
        e.embed_ids(&[ids])?;
        lat.push(t.elapsed().as_secs_f64() * 1e3);
    }
    lat.sort_by(f64::total_cmp);

    let mut runs = Vec::new();
    for (label, texts) in &lengths {
        let docs: Vec<String> = texts.iter().map(|t| spec.doc_text("", t)).collect();
        let seqs = e.tok.encode_batch(&docs)?;
        let avg_tokens = seqs.iter().map(Vec::len).sum::<usize>() as f64 / seqs.len() as f64;
        for &b in &batches {
            // Warm-up with this batch shape so allocation growth is not timed.
            e.embed_many(&seqs[..b.min(seqs.len())], b, usize::MAX, |_| {})?;
            sampler.take();
            let cpu0 = sys::cpu_seconds();
            let probe = sys::LoadProbe::start();
            let t = Instant::now();
            e.embed_many(&seqs, b, usize::MAX, |_| {})?;
            let foreign_load = probe.foreign();
            let secs = t.elapsed().as_secs_f64();
            let cpu = sys::cpu_seconds() - cpu0;
            let (pp, pw) = sampler.take();
            let r = BatchRun {
                length: label.to_string(),
                batch: b,
                chunks: seqs.len(),
                avg_tokens,
                secs,
                chunks_per_sec: seqs.len() as f64 / secs,
                tokens_per_sec: seqs.len() as f64 * avg_tokens / secs,
                cpu_secs_per_chunk: cpu / seqs.len() as f64,
                peak_private: pp,
                peak_ws: pw,
                foreign_load,
            };
            eprintln!(
                "{} t{threads} len {label} ({avg_tokens:.0} tok) batch {b:2}: {:6.1} chunks/s, {:.3} CPU-s/chunk, peak {:.0} MiB private / {:.0} WS, foreign load {:.0} %",
                spec.name, r.chunks_per_sec, r.cpu_secs_per_chunk, pp, pw, foreign_load * 100.0
            );
            runs.push(r);
        }
    }
    let res = BenchResult {
        model: spec.name,
        onnx: spec.onnx,
        threads,
        eco,
        arena,
        disk_mib: spec.disk_bytes(&args.models()) as f64 / (1024.0 * 1024.0),
        dim: e.dim,
        mem_start,
        mem_after_env,
        mem_after_load,
        load_secs_tokenizer: e.tok_load_secs,
        load_secs_session: e.load_secs,
        first_query_ms,
        query_ms_median: lat[lat.len() / 2],
        query_ms_p90: lat[lat.len() * 9 / 10],
        query_tokens: qtokens,
        runs,
        mem_end: sys::mem(),
    };
    eprintln!(
        "{} t{threads}: load tok {:.2} s + session {:.2} s, after load {:.0} MiB private / {:.0} WS, query {:.1} ms (first {:.1})",
        spec.name, res.load_secs_tokenizer, res.load_secs_session, res.mem_after_load.private, res.mem_after_load.ws,
        res.query_ms_median, res.first_query_ms
    );
    let suffix = format!("{}{}", if eco { "-eco" } else { "" }, if arena { "" } else { "-noarena" });
    crate::write_json(&args.out().join("bench").join(format!("{}-t{threads}{suffix}.json", spec.name)), &res)?;
    Ok(())
}
