//! CPU and RAM of continuous listening, simulated in real time: audio
//! packets arrive on a wall-clock schedule (like WASAPI capture) and the
//! detector runs on each one; in between the thread sleeps. Process CPU time
//! over the run divided by wall time gives the share of one core.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::json;
use wakeword::audio::load_wav;
use wakeword::sys;

use crate::Args;
use crate::detector;

pub fn run(args: &Args) -> Result<()> {
    let t_load = Instant::now();
    let mem0 = sys::mem();
    let mut det = detector::build(args)?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    let mem_loaded = sys::mem();

    let wav = load_wav(&PathBuf::from(args.req("wav")?))?;
    let seconds: f64 = args.num("seconds", 120.0);
    let packet_ms: u64 = args.num("packet-ms", 20);
    let packet = (packet_ms * 16) as usize;
    let total = ((seconds * 16_000.0) as usize).min(wav.len());

    let mut hits = Vec::new();
    let mut busy = Vec::with_capacity(total / packet + 1);
    let stamp = sys::cpu_stamp();
    let start = Instant::now();
    let mut pos = 0;
    let mut i = 0u64;
    while pos + packet <= total {
        let due = start + Duration::from_millis((i + 1) * packet_ms);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        let t0 = Instant::now();
        det.push(&wav[pos..pos + packet], pos, &mut hits)?;
        busy.push(t0.elapsed().as_secs_f64() * 1000.0);
        hits.clear();
        pos += packet;
        i += 1;
    }
    let cpu = sys::cpu_since(stamp);
    let mem_end = sys::mem();
    busy.sort_by(f64::total_cmp);
    let q = |p: f64| busy[((busy.len() - 1) as f64 * p).round() as usize];
    let report = json!({
        "engine": det.name(),
        "wav": args.get("wav"),
        "seconds": pos as f64 / 16_000.0,
        "packet_ms": packet_ms,
        "load_ms": load_ms,
        "cpu": cpu,
        "gate": det.gate().map(|(open, n)| json!({"open_pct": 100.0 * open as f64 / pos.max(1) as f64, "openings": n})),
        "busy_ms_per_packet": {"p50": q(0.5), "p90": q(0.9), "p99": q(0.99), "max": q(1.0), "mean": busy.iter().sum::<f64>() / busy.len() as f64},
        "mem_start": mem0,
        "mem_loaded": mem_loaded,
        "mem_end": mem_end,
    });
    let text = serde_json::to_string_pretty(&report)?;
    if let Some(out) = args.get("out") {
        std::fs::write(out, &text)?;
    }
    println!(
        "{}: {:.2} % of one core, {:.3} % of machine (machine busy {:.1} %), packet p50 {:.3} ms p99 {:.3} ms; private {:.1} MB, WS {:.1} MB (loaded {:.1}/{:.1}); load {:.0} ms",
        det.name(),
        cpu.own_pct_of_core,
        cpu.own_pct_of_machine,
        cpu.machine_busy_pct,
        q(0.5),
        q(0.99),
        mem_end.private_mb,
        mem_end.working_set_mb,
        mem_loaded.private_mb,
        mem_loaded.working_set_mb,
        load_ms
    );
    if !report["gate"].is_null() {
        println!("  gate {}", report["gate"]);
    }
    Ok(())
}
