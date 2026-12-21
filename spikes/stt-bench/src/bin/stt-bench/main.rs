//! Benchmark CLI for the STT spike.
//!
//!   stt-bench inspect
//!   stt-bench bench  --engine whisper|parakeet [--model base-q8_0] [--threads 8] [--repeats 1]
//!                    [--sets fleurs,hedda | fleurs:6,hedda] [--reps 5] [--fast-final] [--skip-partials] [--skip-stream]
//!                    [--above-normal]
//!   stt-bench stream --engine ... [--model ...] [--threads 8] [--min-silence 600]
//!   stt-bench matrix [--models base-q8_0,small-q8_0,...,parakeet] [--threads 4,8] [--repeats 1]
//!   stt-bench timing [--models ...] [--threads 8] [--passes 3] [--sets fleurs:6,hedda] [--above-normal]
//!   stt-bench report
//!   stt-bench cpuload
//!
//! `matrix` runs every configuration in its own child process: memory peaks
//! are per-process, and a fresh process is also what the app will do.

mod cpu;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use stt_bench::audio::{comfort_noise, load_wav_16k_mono};
use stt_bench::dictation::{Dictation, DictationConfig, EventKind};
use stt_bench::mem::{self, MemSnapshot, PeakSampler, PhasePeak};
use stt_bench::parakeet::ParakeetEngine;
use stt_bench::textnorm::{score, ErrorCounts};
use stt_bench::vad::SileroVad;
#[cfg(feature = "whisper")]
use stt_bench::whisper::WhisperEngine;
use stt_bench::{ortrt, SpeechEngine, SAMPLE_RATE};

// ---------------------------------------------------------------- paths

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn models_dir() -> PathBuf {
    std::env::var("STT_MODELS").map(PathBuf::from).unwrap_or_else(|_| crate_dir().join("../../models/stt"))
}
fn testdata_dir() -> PathBuf {
    crate_dir().join("testdata")
}
fn out_dir() -> PathBuf {
    crate_dir().join("out")
}
fn vad_model() -> PathBuf {
    models_dir().join("silero-vad/silero_vad.onnx")
}

// ---------------------------------------------------------------- args

struct Args {
    cmd: String,
    kv: HashMap<String, String>,
    flags: Vec<String>,
}

impl Args {
    fn parse() -> Self {
        let mut it = std::env::args().skip(1);
        let cmd = it.next().unwrap_or_else(|| "help".into());
        let mut kv = HashMap::new();
        let mut flags = Vec::new();
        let rest: Vec<String> = it.collect();
        let mut i = 0;
        while i < rest.len() {
            let a = rest[i].trim_start_matches("--").to_string();
            if i + 1 < rest.len() && !rest[i + 1].starts_with("--") {
                kv.insert(a, rest[i + 1].clone());
                i += 2;
            } else {
                flags.push(a);
                i += 1;
            }
        }
        Self { cmd, kv, flags }
    }
    fn get(&self, k: &str, default: &str) -> String {
        self.kv.get(k).cloned().unwrap_or_else(|| default.to_string())
    }
    fn num(&self, k: &str, default: usize) -> usize {
        self.kv.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    fn flag(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
}

// ---------------------------------------------------------------- engines

struct EngineSpec {
    kind: String,
    model: String,
    path: PathBuf,
}

impl EngineSpec {
    fn from_args(a: &Args) -> Result<Self> {
        let kind = a.get("engine", "whisper");
        let model = a.get("model", if kind == "parakeet" { "tdt-0.6b-v3-int8" } else { "base-q8_0" });
        let path = match kind.as_str() {
            "whisper" => models_dir().join("whisper").join(format!("ggml-{model}.bin")),
            "parakeet" => models_dir().join("parakeet-tdt-0.6b-v3-int8"),
            k => bail!("unknown engine {k}"),
        };
        if !path.exists() {
            bail!("model not found: {}", path.display());
        }
        Ok(Self { kind, model, path })
    }

    fn size_mb(&self) -> f64 {
        let bytes = if self.path.is_dir() {
            std::fs::read_dir(&self.path)
                .map(|rd| rd.filter_map(|e| e.ok()).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
                .unwrap_or(0)
        } else {
            std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
        };
        bytes as f64 / (1024.0 * 1024.0)
    }

    fn load(&self, threads: usize) -> Result<Box<dyn SpeechEngine>> {
        Ok(match self.kind.as_str() {
            #[cfg(feature = "whisper")]
            "whisper" => Box::new(WhisperEngine::new(&self.path, threads)?),
            "parakeet" => Box::new(ParakeetEngine::new(&self.path, threads)?),
            k => bail!("engine {k} not compiled in"),
        })
    }
}

// ---------------------------------------------------------------- data

struct Clip {
    name: String,
    text: String,
    pcm: Vec<f32>,
}

#[derive(Deserialize)]
struct ManifestLine {
    audio: String,
    text: String,
}

fn load_set(name: &str) -> Result<Vec<Clip>> {
    let dir = testdata_dir().join(name);
    let manifest = std::fs::read_to_string(dir.join("manifest.jsonl"))
        .with_context(|| format!("{}/manifest.jsonl missing; run scripts/ first", dir.display()))?;
    let mut clips = Vec::new();
    for line in manifest.lines().filter(|l| !l.trim().is_empty()) {
        // PowerShell may write a BOM on the first line.
        let m: ManifestLine = serde_json::from_str(line.trim_start_matches('\u{feff}'))?;
        let pcm = load_wav_16k_mono(&dir.join(&m.audio))?;
        clips.push(Clip { name: m.audio, text: m.text, pcm });
    }
    Ok(clips)
}

fn secs(pcm: &[f32]) -> f64 {
    pcm.len() as f64 / SAMPLE_RATE as f64
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

// ---------------------------------------------------------------- results

#[derive(Serialize, Deserialize, Clone)]
struct Item {
    audio: String,
    audio_s: f64,
    decode_ms: f64,
    reference: String,
    hypothesis: String,
    wer: f64,
}

#[derive(Serialize, Deserialize, Clone)]
struct SetResult {
    name: String,
    clips: usize,
    audio_s: f64,
    /// Total decode time per repeat; RTF uses the median.
    decode_s_runs: Vec<f64>,
    rtf: f64,
    wer: f64,
    cer: f64,
    items: Vec<Item>,
}

#[derive(Serialize, Deserialize, Clone)]
struct PartialCost {
    window_s: f64,
    /// Cost of one live-preview decode (Whisper: shrunken audio_ctx).
    partial_ms: f64,
    /// Cost of a full-quality decode of the same window.
    full_ms: f64,
    partial_text: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct FinalInfo {
    segment_s: f64,
    silence_wait_ms: f64,
    queue_ms: f64,
    decode_ms: f64,
    latency_ms: f64,
    text: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct StreamResult {
    audio_s: f64,
    vad_load_ms: f64,
    /// Extra private memory for Silero (+ ORT runtime if not yet loaded).
    vad_private_delta_mb: f64,
    vad_us_per_frame: f64,
    partials: usize,
    partial_ms_median: f64,
    partial_ms_max: f64,
    finals: Vec<FinalInfo>,
    /// Push-to-talk case: user ends the session, no silence timeout.
    ptt_final_ms: f64,
    peak: PhasePeak,
    timeline: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone)]
struct BenchResult {
    engine: String,
    model: String,
    threads: usize,
    #[serde(default)]
    fast_final: bool,
    model_mb: f64,
    load_ms: f64,
    first_decode_ms: f64,
    warm_decode_ms: f64,
    first_clip_s: f64,
    mem_start: MemSnapshot,
    mem_after_load: MemSnapshot,
    load_peak: PhasePeak,
    decode_peak: PhasePeak,
    mem_after_decode: MemSnapshot,
    mem_end: MemSnapshot,
    sets: Vec<SetResult>,
    partial: Vec<PartialCost>,
    stream: Option<StreamResult>,
    /// Machine-wide CPU busy % and share of *other* processes during the
    /// timed dataset decode.
    cpu_busy_pct: f64,
    cpu_others_pct: f64,
}

// ---------------------------------------------------------------- commands

fn main() -> Result<()> {
    let a = Args::parse();
    match a.cmd.as_str() {
        "inspect" => inspect(),
        "bench" => bench(&a),
        "stream" => stream_cmd(&a),
        "matrix" => matrix(&a),
        "report" => report(),
        "timing" => timing(&a),
        "cpuload" => {
            // Machine-wide CPU load over 3 s, to check for contention before timing runs.
            let s = cpu::stamp();
            std::thread::sleep(std::time::Duration::from_secs(3));
            let (busy, _) = cpu::usage_since(s);
            println!("CPU busy (all cores, 3 s): {busy:.0} %");
            Ok(())
        }
        _ => {
            eprintln!("usage: stt-bench inspect | bench | stream | matrix | timing | report | cpuload  (see source header)");
            Ok(())
        }
    }
}

fn inspect() -> Result<()> {
    // Proves the ARM64 SIMD paths (NEON, DOTPROD, MATMUL_INT8) were compiled in.
    #[cfg(feature = "whisper")]
    println!("whisper.cpp: {}\n", whisper_rs::print_system_info());
    let vad = SileroVad::new(&vad_model())?;
    println!("silero_vad.onnx\n{}", ortrt::describe(vad.session()));
    let p = ParakeetEngine::new(&models_dir().join("parakeet-tdt-0.6b-v3-int8"), 4)?;
    for (n, s) in p.sessions() {
        println!("{n}\n{}", ortrt::describe(s));
    }
    Ok(())
}

fn bench(a: &Args) -> Result<()> {
    let spec = EngineSpec::from_args(a)?;
    let threads = a.num("threads", 8);
    let repeats = a.num("repeats", 1).max(1);
    let sets: Vec<String> = a.get("sets", "fleurs,hedda").split(',').map(String::from).collect();
    // Decode the datasets with the cheap partial mode, to see whether it is
    // good enough for final text as well.
    let fast_final = a.flag("fast-final");
    if a.flag("above-normal") {
        cpu::raise_priority();
    }

    // Load test audio before the engine so its memory is part of the
    // baseline, not of the engine numbers.
    let data: Vec<(String, Vec<Clip>)> = sets
        .iter()
        .map(|s| {
            let (name, limit) = match s.split_once(':') {
                Some((n, l)) => (n.to_string(), l.parse().unwrap_or(usize::MAX)),
                None => (s.clone(), usize::MAX),
            };
            let mut clips = load_set(&name)?;
            clips.truncate(limit);
            Ok((name, clips))
        })
        .collect::<Result<_>>()?;
    let warm_clip = data.iter().flat_map(|(_, c)| c.iter()).find(|c| c.name.starts_with("hedda_01")).unwrap_or(&data[0].1[0]);
    let warm_pcm = warm_clip.pcm.clone();

    let mem_start = mem::snapshot();
    let sampler = PeakSampler::start();
    let t = Instant::now();
    let mut engine = spec.load(threads)?;
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;
    let load_peak = sampler.finish();
    let mem_after_load = mem::snapshot();
    eprintln!("[{}] t={threads} loaded in {load_ms:.0} ms, private {:.0} MB", engine.name(), mem_after_load.private_mb);

    // The assistant process is short-lived, so the very first decode
    // (lazy buffer allocation, page faults on the weights) is what the user
    // actually feels.
    let t = Instant::now();
    engine.transcribe(&warm_pcm)?;
    let first_decode_ms = t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    engine.transcribe(&warm_pcm)?;
    let warm_decode_ms = t.elapsed().as_secs_f64() * 1000.0;

    let sampler = PeakSampler::start();
    let cpu0 = cpu::stamp();
    let mut set_results = Vec::new();
    for (name, clips) in &data {
        let mut runs = Vec::new();
        let mut items = Vec::new();
        let mut counts = ErrorCounts::default();
        for r in 0..repeats {
            let mut total = 0.0;
            for c in clips {
                let t = Instant::now();
                let tr = if fast_final { engine.transcribe_partial(&c.pcm)? } else { engine.transcribe(&c.pcm)? };
                let d = t.elapsed().as_secs_f64();
                total += d;
                if r == 0 {
                    let e = score(&c.text, &tr.text);
                    counts.add(e);
                    items.push(Item {
                        audio: c.name.clone(),
                        audio_s: secs(&c.pcm),
                        decode_ms: d * 1000.0,
                        reference: c.text.clone(),
                        hypothesis: tr.text,
                        wer: e.wer(),
                    });
                }
            }
            runs.push(total);
        }
        let audio_s: f64 = clips.iter().map(|c| secs(&c.pcm)).sum();
        let rtf = median(&runs) / audio_s;
        eprintln!(
            "[{}] {name}: WER {:.1}% CER {:.1}% RTF {:.3} ({} clips, {:.0} s)",
            engine.name(),
            counts.wer() * 100.0,
            counts.cer() * 100.0,
            rtf,
            clips.len(),
            audio_s
        );
        set_results.push(SetResult {
            name: name.clone(),
            clips: clips.len(),
            audio_s,
            decode_s_runs: runs,
            rtf,
            wer: counts.wer(),
            cer: counts.cer(),
            items,
        });
    }
    let (cpu_busy_pct, cpu_others_pct) = cpu::usage_since(cpu0);
    let decode_peak = sampler.finish();
    let mem_after_decode = mem::snapshot();

    let partial = if a.flag("skip-partials") { Vec::new() } else { partial_costs(engine.as_mut(), &data, a.num("reps", 5))? };
    let stream = if a.flag("skip-stream") { None } else { Some(run_stream(engine.as_mut(), &data, a)?) };

    let res = BenchResult {
        engine: spec.kind.clone(),
        model: spec.model.clone(),
        threads,
        fast_final,
        model_mb: spec.size_mb(),
        load_ms,
        first_decode_ms,
        warm_decode_ms,
        first_clip_s: secs(&warm_pcm),
        mem_start,
        mem_after_load,
        load_peak,
        decode_peak,
        mem_after_decode,
        mem_end: mem::snapshot(),
        sets: set_results,
        partial,
        stream,
        cpu_busy_pct,
        cpu_others_pct,
    };
    let out = a.kv.get("out").map(PathBuf::from).unwrap_or_else(|| {
        let suffix = if fast_final { "-fastfinal" } else { "" };
        out_dir().join(format!("{}-{}-t{}{suffix}.json", spec.kind, spec.model, threads))
    });
    std::fs::create_dir_all(out.parent().unwrap())?;
    std::fs::write(&out, serde_json::to_string_pretty(&res)?)?;
    eprintln!("wrote {}", out.display());
    Ok(())
}

/// Partial-decode cost for 3/6/10 s windows, median of `reps` runs each.
fn partial_costs(engine: &mut dyn SpeechEngine, data: &[(String, Vec<Clip>)], reps: usize) -> Result<Vec<PartialCost>> {
    let longest = data
        .iter()
        .flat_map(|(_, c)| c.iter())
        .max_by_key(|c| c.pcm.len())
        .ok_or_else(|| anyhow!("no clips"))?;
    let mut out = Vec::new();
    for w in [3.0, 6.0, 10.0] {
        let n = ((w * SAMPLE_RATE as f64) as usize).min(longest.pcm.len());
        let pcm = &longest.pcm[..n];
        let mut p = Vec::new();
        let mut f = Vec::new();
        let mut text = String::new();
        for _ in 0..reps.max(1) {
            let t = Instant::now();
            text = engine.transcribe_partial(pcm)?.text;
            p.push(t.elapsed().as_secs_f64() * 1000.0);
            let t = Instant::now();
            engine.transcribe(pcm)?;
            f.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        eprintln!("[{}] window {w:>4.1} s: partial {:.0} ms, full {:.0} ms", engine.name(), median(&p), median(&f));
        out.push(PartialCost { window_s: w, partial_ms: median(&p), full_ms: median(&f), partial_text: text });
    }
    Ok(out)
}

/// Builds a fake dictation: lead-in noise, then several utterances with
/// pauses longer than the VAD timeout, i.e. several segments.
fn dictation_audio(data: &[(String, Vec<Clip>)]) -> Vec<f32> {
    // FLEURS: a 6-10 s clip, long enough for several partials.
    let pick = |prefix: &str| {
        data.iter().flat_map(|(_, c)| c.iter()).find(|c| {
            c.name.starts_with(prefix) && (prefix != "fleurs_" || (6.0..=10.0).contains(&secs(&c.pcm)))
        })
    };
    let mut seed = 7u32;
    let mut audio = comfort_noise(SAMPLE_RATE * 8 / 10, &mut seed);
    let mut used = 0;
    for prefix in ["hedda_01", "hedda_04", "fleurs_", "hedda_08"] {
        if let Some(c) = pick(prefix) {
            audio.extend_from_slice(&c.pcm);
            audio.extend(comfort_noise(SAMPLE_RATE * 3 / 2, &mut seed));
            used += 1;
        }
    }
    if used == 0 {
        audio.extend_from_slice(&data[0].1[0].pcm);
        audio.extend(comfort_noise(SAMPLE_RATE * 3 / 2, &mut seed));
    }
    audio
}

fn run_stream(engine: &mut dyn SpeechEngine, data: &[(String, Vec<Clip>)], a: &Args) -> Result<StreamResult> {
    let audio = dictation_audio(data);
    let before = mem::snapshot();
    let t = Instant::now();
    let vad = SileroVad::new(&vad_model())?;
    let vad_load_ms = t.elapsed().as_secs_f64() * 1000.0;
    let vad_private_delta_mb = mem::snapshot().private_mb - before.private_mb;

    let mut cfg = DictationConfig::default();
    cfg.vad.min_silence_ms = a.num("min-silence", 600) as u32;
    let name = engine.name();
    let sampler = PeakSampler::start();
    let mut d = Dictation::new(engine, vad, cfg);
    // 30 ms packets, like a WASAPI capture callback would deliver them.
    let chunk = SAMPLE_RATE * 30 / 1000;
    let mut timeline = Vec::new();
    let mut partial_ms = Vec::new();
    let mut finals = Vec::new();
    for c in audio.chunks(chunk) {
        for ev in d.push(c)? {
            let line = match &ev.kind {
                EventKind::SpeechStart => format!("{:>8.0} ms  speech start", ev.at_ms),
                EventKind::Partial { text, window_s, decode_ms } => {
                    partial_ms.push(*decode_ms);
                    format!("{:>8.0} ms  partial ({window_s:.1} s, {decode_ms:.0} ms): {text}", ev.at_ms)
                }
                EventKind::Final { text, segment_s, silence_wait_ms, queue_ms, decode_ms, latency_ms } => {
                    finals.push(FinalInfo {
                        segment_s: *segment_s,
                        silence_wait_ms: *silence_wait_ms,
                        queue_ms: *queue_ms,
                        decode_ms: *decode_ms,
                        latency_ms: *latency_ms,
                        text: text.clone(),
                    });
                    format!(
                        "{:>8.0} ms  FINAL ({segment_s:.1} s; wait {silence_wait_ms:.0} + queue {queue_ms:.0} + decode {decode_ms:.0} = {latency_ms:.0} ms): {text}",
                        ev.at_ms
                    )
                }
            };
            if a.flag("verbose") {
                eprintln!("{line}");
            }
            timeline.push(line);
        }
    }
    let vad_us_per_frame = d.vad_time.as_secs_f64() * 1e6 / d.vad_frames.max(1) as f64;
    drop(d);
    let peak = sampler.finish();

    // Push-to-talk: the user releases/presses the key right after speaking,
    // so the full utterance is decoded without any silence timeout.
    let longest_final = finals.iter().map(|f| f.segment_s).fold(0.0, f64::max);
    let ptt_clip = data.iter().flat_map(|(_, c)| c.iter()).find(|c| c.name.starts_with("hedda_04")).map(|c| c.pcm.clone());
    let ptt_final_ms = match ptt_clip {
        Some(pcm) => {
            let t = Instant::now();
            engine.transcribe(&pcm)?;
            t.elapsed().as_secs_f64() * 1000.0
        }
        None => f64::NAN,
    };

    let lat: Vec<f64> = finals.iter().map(|f| f.latency_ms).collect();
    eprintln!(
        "[{name}] stream: {} partials (median {:.0} ms), {} finals, median end-of-speech latency {:.0} ms (longest segment {:.1} s), VAD {:.0} us/frame",
        partial_ms.len(),
        median(&partial_ms),
        finals.len(),
        median(&lat),
        longest_final,
        vad_us_per_frame
    );
    Ok(StreamResult {
        audio_s: secs(&audio),
        vad_load_ms,
        vad_private_delta_mb,
        vad_us_per_frame,
        partials: partial_ms.len(),
        partial_ms_median: median(&partial_ms),
        partial_ms_max: partial_ms.iter().cloned().fold(0.0, f64::max),
        finals,
        ptt_final_ms,
        peak,
        timeline,
    })
}

fn stream_cmd(a: &Args) -> Result<()> {
    let spec = EngineSpec::from_args(a)?;
    let threads = a.num("threads", 8);
    let data = vec![("hedda".to_string(), load_set("hedda")?), ("fleurs".to_string(), load_set("fleurs")?)];
    let mut engine = spec.load(threads)?;
    engine.transcribe(&data[0].1[0].pcm)?; // warm-up, as the app would do while the pill animates in
    let mut args_verbose = Args { cmd: a.cmd.clone(), kv: a.kv.clone(), flags: a.flags.clone() };
    args_verbose.flags.push("verbose".into());
    let r = run_stream(engine.as_mut(), &data, &args_verbose)?;
    println!("{}", serde_json::to_string_pretty(&r.finals)?);
    Ok(())
}

fn matrix(a: &Args) -> Result<()> {
    let models: Vec<String> = a
        .get("models", "base-q8_0,small-q8_0,medium-q5_0,large-v3-turbo-q5_0,large-v3-turbo-q8_0,parakeet")
        .split(',')
        .map(String::from)
        .collect();
    let threads: Vec<String> = a.get("threads", "4,8").split(',').map(String::from).collect();
    let repeats = a.get("repeats", "1");
    let exe = std::env::current_exe()?;
    for m in &models {
        for t in &threads {
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("bench").args(["--threads", t, "--repeats", &repeats]);
            if m == "parakeet" {
                cmd.args(["--engine", "parakeet"]);
            } else {
                cmd.args(["--engine", "whisper", "--model", m]);
            }
            for f in ["skip-stream", "skip-partials"] {
                if a.flag(f) {
                    cmd.arg(format!("--{f}"));
                }
            }
            eprintln!("=== {m} t={t}");
            let st = cmd.status()?;
            if !st.success() {
                eprintln!("!!! {m} t={t} failed: {st}");
            }
        }
    }
    report()
}

fn read_results(dir: &std::path::Path) -> Result<Vec<BenchResult>> {
    let mut rows: Vec<BenchResult> = Vec::new();
    if !dir.is_dir() {
        return Ok(rows);
    }
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.extension().is_some_and(|x| x == "json") {
            let r: BenchResult = serde_json::from_str(&std::fs::read_to_string(&p)?).with_context(|| p.display().to_string())?;
            rows.push(r);
        }
    }
    Ok(rows)
}

/// Repeated timing passes (out/timing/*.json, written by `timing`): median
/// per configuration, so a single run disturbed by other processes does not
/// dominate.
fn timing_table() -> Result<String> {
    let rows = read_results(&out_dir().join("timing"))?;
    let mut groups: std::collections::BTreeMap<(String, i64, String, usize), Vec<BenchResult>> = Default::default();
    for r in rows {
        groups.entry((r.engine.clone(), r.model_mb as i64, r.model.clone(), r.threads)).or_default().push(r);
    }
    let mut s = String::new();
    s.push_str("| Engine/Modell | Thr | Läufe | Laden | 1. Decode (2,9 s Audio) | RTF (Teilmenge) | Partial 3 / 6 / 10 s | Voll 3 / 6 / 10 s | Partial im Stream | Sprechende → Final | davon Decode | PTT-Final (6,6 s Audio) | CPU fremd % je Lauf |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for ((engine, _, model, threads), runs) in groups {
        let m = |f: &dyn Fn(&BenchResult) -> f64| median(&runs.iter().map(f).collect::<Vec<_>>());
        // Background load only ever adds time, so the minimum is the best
        // estimate of the undisturbed cost; it is shown next to the median.
        let lo = |f: &dyn Fn(&BenchResult) -> f64| runs.iter().map(f).fold(f64::INFINITY, f64::min);
        let windows = |sel: fn(&PartialCost) -> f64| {
            (0..3)
                .map(|i| {
                    let f = |r: &BenchResult| r.partial.get(i).map(sel).unwrap_or(f64::NAN);
                    format!("{:.0} ({:.0})", m(&f), lo(&f))
                })
                .collect::<Vec<_>>()
                .join(" / ")
        };
        let stream_med = |sel: fn(&FinalInfo) -> f64| {
            let f = |r: &BenchResult| r.stream.as_ref().map(|st| median(&st.finals.iter().map(sel).collect::<Vec<_>>())).unwrap_or(f64::NAN);
            format!("{:.0} ({:.0})", m(&f), lo(&f))
        };
        let med_min = |f: &dyn Fn(&BenchResult) -> f64| format!("{:.0} ({:.0})", m(f), lo(f));
        let others: Vec<String> = runs.iter().map(|r| format!("{:.0}", r.cpu_others_pct)).collect();
        s.push_str(&format!(
            "| {engine}/{model} | {threads} | {} | {} | {} | {:.3} | {} | {} | {} | {} | {} | {} | {} |\n",
            runs.len(),
            med_min(&|r| r.load_ms),
            med_min(&|r| r.first_decode_ms),
            m(&|r| r.sets.iter().find(|x| x.name == "fleurs").map(|x| x.rtf).unwrap_or(f64::NAN)),
            windows(|p| p.partial_ms),
            windows(|p| p.full_ms),
            med_min(&|r| r.stream.as_ref().map(|st| st.partial_ms_median).unwrap_or(f64::NAN)),
            stream_med(|f| f.latency_ms),
            stream_med(|f| f.decode_ms),
            med_min(&|r| r.stream.as_ref().map(|st| st.ptt_final_ms).unwrap_or(f64::NAN)),
            others.join("/"),
        ));
    }
    Ok(s)
}

/// Repeated, interleaved timing passes on a small subset (Hedda + first
/// FLEURS clips). Interleaving spreads background load from other processes
/// over all configurations instead of hitting one of them for a whole run.
fn timing(a: &Args) -> Result<()> {
    let models: Vec<String> = a
        .get("models", "base-q8_0,small-q8_0,large-v3-turbo-q5_0,parakeet")
        .split(',')
        .map(String::from)
        .collect();
    let threads: Vec<String> = a.get("threads", "8").split(',').map(String::from).collect();
    let passes = a.num("passes", 3);
    let sets = a.get("sets", "fleurs:6,hedda");
    let dir = out_dir().join("timing");
    std::fs::create_dir_all(&dir)?;
    let exe = std::env::current_exe()?;
    for pass in 0..passes {
        for m in &models {
            for t in &threads {
                let out = dir.join(format!("{}-t{t}-p{pass}.json", m.replace('/', "_")));
                if out.exists() {
                    continue; // resumable
                }
                let mut cmd = std::process::Command::new(&exe);
                cmd.arg("bench").args(["--threads", t, "--sets", &sets, "--reps", "3", "--out"]).arg(&out);
                if a.flag("above-normal") {
                    cmd.arg("--above-normal");
                }
                if m == "parakeet" {
                    cmd.args(["--engine", "parakeet"]);
                } else {
                    cmd.args(["--engine", "whisper", "--model", m]);
                }
                eprintln!("=== pass {pass} {m} t={t}");
                if !cmd.status()?.success() {
                    eprintln!("!!! failed");
                }
            }
        }
    }
    report()
}

/// Collects out/*.json into out/summary.md (one table, numbers only).
fn report() -> Result<()> {
    let mut rows = read_results(&out_dir())?;
    rows.sort_by(|a, b| (a.engine.clone(), a.model_mb as i64, a.threads).cmp(&(b.engine.clone(), b.model_mb as i64, b.threads)));
    let mut s = String::new();
    s.push_str("| Engine/Modell | Thr | Datei MB | Laden ms | 1. Decode ms | WER FLEURS | CER FLEURS | WER FLEURS ≤30 s | WER Hedda | RTF FLEURS | WS nach Laden MB | WS Peak Decode MB | Privat nach Laden MB | Privat Peak Decode MB | Partial 3/6/10 s ms | Voll 3/6/10 s ms | Ende->Final ms (Median) | CPU fremd % |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for r in &rows {
        let set = |n: &str| r.sets.iter().find(|x| x.name == n);
        let f = set("fleurs");
        let h = set("hedda");
        let pc = |sel: fn(&PartialCost) -> f64| r.partial.iter().map(|p| format!("{:.0}", sel(p))).collect::<Vec<_>>().join(" / ");
        let lat = r.stream.as_ref().map(|st| median(&st.finals.iter().map(|f| f.latency_ms).collect::<Vec<_>>())).unwrap_or(f64::NAN);
        s.push_str(&format!(
            "| {}/{} | {} | {:.0} | {:.0} | {:.0} | {} | {} | {} | {} | {} | {:.0} | {:.0} | {:.0} | {:.0} | {} | {} | {:.0} | {:.0} |\n",
            r.engine,
            if r.fast_final { format!("{} (schnell)", r.model) } else { r.model.clone() },
            r.threads,
            r.model_mb,
            r.load_ms,
            r.first_decode_ms,
            f.map(|x| format!("{:.1} %", x.wer * 100.0)).unwrap_or_default(),
            f.map(|x| format!("{:.1} %", x.cer * 100.0)).unwrap_or_default(),
            // Dictation segments are short; Whisper's 30 s windowing on the two
            // long clips is a separate failure mode worth seeing on its own.
            f.map(|x| {
                let mut c = ErrorCounts::default();
                x.items.iter().filter(|i| i.audio_s <= 30.0).for_each(|i| c.add(score(&i.reference, &i.hypothesis)));
                format!("{:.1} %", c.wer() * 100.0)
            })
            .unwrap_or_default(),
            h.map(|x| format!("{:.1} %", x.wer * 100.0)).unwrap_or_default(),
            f.map(|x| format!("{:.3}", x.rtf)).unwrap_or_default(),
            // Deltas to the process start (test audio already loaded), so the
            // columns show what the engine itself costs.
            r.mem_after_load.working_set_mb - r.mem_start.working_set_mb,
            r.decode_peak.working_set_mb - r.mem_start.working_set_mb,
            r.mem_after_load.private_mb - r.mem_start.private_mb,
            r.decode_peak.private_mb - r.mem_start.private_mb,
            pc(|p| p.partial_ms),
            pc(|p| p.full_ms),
            lat,
            r.cpu_others_pct,
        ));
    }
    let timing = timing_table()?;
    if timing.lines().count() > 2 {
        s.push_str("\n### Wiederholte Zeitmessungen: Median (Minimum) über alle Durchgänge, Zeiten in ms\n\n");
        s.push_str(&timing);
    }
    let path = out_dir().join("summary.md");
    std::fs::write(&path, &s)?;
    println!("{s}");
    eprintln!("wrote {}", path.display());
    Ok(())
}
