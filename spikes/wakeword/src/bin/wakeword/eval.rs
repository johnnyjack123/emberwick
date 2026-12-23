//! Recall, latency and false accepts per hour.
//!
//! Positives come as one long WAV with a JSON list of events (sample ranges
//! of each spoken wake phrase plus labels such as voice and noise
//! condition). Negatives are playlists of WAV files streamed back to back,
//! so the detector runs exactly as it would on a live microphone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use wakeword::audio::load_wav;
use wakeword::sys;

use crate::Args;
use crate::detector::{self, Hit};

const SR: f64 = 16_000.0;

#[derive(Deserialize)]
struct PosEvents {
    events: Vec<Event>,
}

#[derive(Deserialize, Clone)]
struct Event {
    start: usize,
    end: usize,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

type Gate = Option<(usize, usize)>;

fn run_stream(args: &Args, files: &[PathBuf]) -> Result<(Vec<Hit>, usize, f64, Vec<(usize, String)>, Gate)> {
    let mut det = detector::build(args)?;
    let stamp = sys::cpu_stamp();
    let mut pos = 0usize;
    let mut hits = Vec::new();
    let mut starts = Vec::new();
    for f in files {
        let wav = load_wav(f)?;
        starts.push((pos, f.file_name().unwrap().to_string_lossy().to_string()));
        for block in wav.chunks(16_000) {
            det.push(block, pos, &mut hits)?;
            pos += block.len();
        }
        // Keep only interesting scores; a 5 h stream has 225k chunks.
        hits.retain(|h| h.score >= 0.05);
    }
    let cpu = sys::cpu_since(stamp);
    Ok((hits, pos, cpu.own_cpu_s, starts, det.gate()))
}

fn gate_json(gate: Gate, total: usize) -> serde_json::Value {
    match gate {
        Some((open, openings)) => json!({"open_pct": 100.0 * open as f64 / total.max(1) as f64, "openings": openings}),
        None => serde_json::Value::Null,
    }
}

fn file_at(starts: &[(usize, String)], at: usize) -> (String, f64) {
    let i = starts.partition_point(|(p, _)| *p <= at).saturating_sub(1);
    let (p, name) = &starts[i];
    (name.clone(), (at - p) as f64 / SR)
}

/// Rising edges above `th`, at most one per `debounce` samples.
fn triggers(hits: &[Hit], th: f32, debounce: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut last: Option<usize> = None;
    for h in hits {
        if h.score >= th && last.is_none_or(|l| h.at > l + debounce) {
            out.push(h.at);
        }
        if h.score >= th {
            last = Some(h.at);
        }
    }
    out
}

pub fn run(args: &Args) -> Result<()> {
    let engine = args.get("engine").unwrap_or("oww").to_string();
    let thresholds: Vec<f32> = if engine == "kws" {
        vec![0.5]
    } else {
        args.get("thresholds").unwrap_or("0.3,0.5,0.7,0.8,0.9,0.95").split(',').map(|s| s.parse().unwrap()).collect()
    };
    let slack = (args.num("slack", 1.5f64) * SR) as usize;
    let debounce = (args.num("debounce", 2.0f64) * SR) as usize;
    let mem_before = sys::mem();
    let mut report = json!({
        "engine": engine,
        "vad": args.flag("vad"),
        "args": args.kv,
        "flags": args.flags,
    });

    if let Some(pos_path) = args.get("pos") {
        let pos_path = PathBuf::from(pos_path);
        let ev: PosEvents = serde_json::from_str(&std::fs::read_to_string(pos_path.with_extension("json"))?)?;
        let (hits, total, cpu_s, _, gate) = run_stream(args, std::slice::from_ref(&pos_path))?;
        let mut per_th = Vec::new();
        for &th in &thresholds {
            let mut groups: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            let mut lat = Vec::new();
            let mut found = 0;
            let mut missed = Vec::new();
            for e in &ev.events {
                let hit = hits.iter().find(|h| h.score >= th && h.at >= e.start && h.at <= e.end + slack);
                if let Some(h) = hit {
                    found += 1;
                    lat.push(h.at as f64 / SR * 1000.0 - e.end as f64 / SR * 1000.0);
                } else {
                    missed.push(e.labels.clone());
                }
                for (k, v) in &e.labels {
                    if k == "file" {
                        continue;
                    }
                    let g = groups.entry(format!("{k}={v}")).or_default();
                    g.1 += 1;
                    if hit.is_some() {
                        g.0 += 1;
                    }
                }
            }
            // Triggers outside any event window (noise between the phrases).
            let extra = triggers(&hits, th, debounce)
                .into_iter()
                .filter(|&t| !ev.events.iter().any(|e| t >= e.start && t <= e.end + slack))
                .count();
            lat.sort_by(f64::total_cmp);
            let q = |p: f64| if lat.is_empty() { f64::NAN } else { lat[((lat.len() - 1) as f64 * p).round() as usize] };
            per_th.push(json!({
                "threshold": th,
                "recall": found as f64 / ev.events.len() as f64,
                "found": found,
                "events": ev.events.len(),
                "latency_ms_p50": q(0.5),
                "latency_ms_p90": q(0.9),
                "extra_triggers": extra,
                "groups": groups.iter().map(|(k, (a, n))| (k.clone(), json!({"recall": *a as f64 / *n as f64, "n": n}))).collect::<BTreeMap<_, _>>(),
                "missed_sample": missed.into_iter().take(40).collect::<Vec<_>>(),
            }));
        }
        report["positives"] = json!({
            "file": pos_path.display().to_string(),
            "audio_h": total as f64 / SR / 3600.0,
            "cpu_s": cpu_s,
            "gate": gate_json(gate, total),
            "per_threshold": per_th,
            // Max score and first hit per event, for cross-tabulation offline.
            "per_event": ev.events.iter().map(|e| {
                let win: Vec<&Hit> = hits.iter().filter(|h| h.at >= e.start && h.at <= e.end + slack).collect();
                let max = win.iter().map(|h| h.score).fold(0.0f32, f32::max);
                let first = win.iter().find(|h| h.score >= 0.5).map(|h| (h.at as f64 - e.end as f64) / SR * 1000.0);
                json!({"labels": e.labels, "max": max, "lat_ms_at_0.5": first})
            }).collect::<Vec<_>>(),
        });
    }

    let mut negs = Vec::new();
    if let Some(list) = args.get("neg") {
        for item in list.split(',') {
            let (name, path) = item.split_once('=').with_context(|| format!("--neg expects name=playlist, got {item}"))?;
            let files = read_playlist(Path::new(path))?;
            let (hits, total, cpu_s, starts, gate) = run_stream(args, &files)?;
            let hours = total as f64 / SR / 3600.0;
            let mut per_th = Vec::new();
            for &th in &thresholds {
                let t = triggers(&hits, th, debounce);
                let examples: Vec<Value> = t.iter().take(25).map(|&at| {
                    let (f, s) = file_at(&starts, at);
                    json!({"file": f, "t": (s * 100.0).round() / 100.0})
                }).collect();
                per_th.push(json!({"threshold": th, "false_accepts": t.len(), "per_hour": t.len() as f64 / hours, "examples": examples}));
            }
            let top: Vec<f32> = {
                let mut s: Vec<f32> = hits.iter().map(|h| h.score).collect();
                s.sort_by(|a, b| b.total_cmp(a));
                s.into_iter().take(10).collect()
            };
            negs.push(json!({"name": name, "hours": hours, "cpu_s": cpu_s, "gate": gate_json(gate, total), "rtf": cpu_s / (hours * 3600.0), "top_scores": top, "per_threshold": per_th}));
        }
    }
    report["negatives"] = json!(negs);
    let m = sys::mem();
    report["mem"] = json!({"before_mb": mem_before.private_mb, "private_mb": m.private_mb, "working_set_mb": m.working_set_mb, "peak_private_mb": m.peak_private_mb, "peak_working_set_mb": m.peak_working_set_mb});

    let text = serde_json::to_string_pretty(&report)?;
    if let Some(out) = args.get("out") {
        if let Some(dir) = Path::new(out).parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(out, &text)?;
    }
    print_summary(&report);
    Ok(())
}

pub fn read_playlist(path: &Path) -> Result<Vec<PathBuf>> {
    let base = path.parent().unwrap_or(Path::new("."));
    Ok(std::fs::read_to_string(path)
        .with_context(|| format!("read {}", path.display()))?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| if Path::new(l).is_absolute() { PathBuf::from(l) } else { base.join(l) })
        .collect())
}

fn print_summary(r: &Value) {
    if let Some(p) = r.get("positives") {
        for t in p["per_threshold"].as_array().unwrap() {
            println!(
                "pos th={:.2} recall={:.3} ({}/{}) lat p50={:.0} ms p90={:.0} ms extra={}",
                t["threshold"].as_f64().unwrap(),
                t["recall"].as_f64().unwrap(),
                t["found"],
                t["events"],
                t["latency_ms_p50"].as_f64().unwrap_or(f64::NAN),
                t["latency_ms_p90"].as_f64().unwrap_or(f64::NAN),
                t["extra_triggers"]
            );
        }
        println!("pos cpu {:.1} s", p["cpu_s"].as_f64().unwrap());
    }
    for n in r["negatives"].as_array().unwrap() {
        for t in n["per_threshold"].as_array().unwrap() {
            println!(
                "neg {} ({:.2} h) th={:.2} FA={} ({:.2}/h)",
                n["name"].as_str().unwrap(),
                n["hours"].as_f64().unwrap(),
                t["threshold"].as_f64().unwrap(),
                t["false_accepts"],
                t["per_hour"].as_f64().unwrap()
            );
        }
        println!("neg {} rtf {:.4} gate {} top {:?}", n["name"].as_str().unwrap(), n["rtf"].as_f64().unwrap(), n["gate"], n["top_scores"]);
    }
    println!("mem {}", r["mem"]);
}
