//! Freely typed wake phrase: Silero gate -> small CTC recogniser on
//! overlapping windows -> keyword Viterbi over the posteriors.
//!
//! `asr-dump` runs gate + recogniser once over a test source and stores the
//! posteriors (quantised to 0.1 nat), so `asr-eval` can score any number of
//! phrases and matcher settings without running the model again. The same
//! code runs live in `AsrDet` (used by `eval` and `cpu`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use wakeword::audio::load_wav;
use wakeword::ctc::{ChunkConfig, ChunkedCtc, CtcModel, Frame, argmax};
use wakeword::g2p;
use wakeword::kwspot::{Emissions, Phrase, SpotConfig, Spotter};
use wakeword::ortrt::SessionOpts;
use wakeword::sys;

use crate::Args;
use crate::detector::{Detector, Gated, Hit};
use crate::eval::read_playlist;

const SR: f64 = 16_000.0;

pub fn chunk_cfg(args: &Args) -> ChunkConfig {
    ChunkConfig::from_secs(args.num("hop", 0.4), args.num("left", 0.8), args.num("right", 0.3))
}

fn is_phone_model(tokens: &[String]) -> bool {
    tokens.iter().any(|t| t == "ʃ")
}

pub fn emissions(tokens: &[String], blank: usize, sep: Option<usize>) -> Emissions {
    let phone = is_phone_model(tokens);
    let ignorable = if phone { g2p::IGNORABLE.iter().filter_map(|s| tokens.iter().position(|t| t == s)).collect() } else { Vec::new() };
    Emissions { blank, ignorable, sep: if phone { None } else { sep } }
}

pub fn build_phrase(text: &str, tokens: &[String], args: &Args) -> Phrase {
    if is_phone_model(tokens) {
        let m = g2p::MatchOpts { class_w: args.num("class-w", 0.6), neigh_w: args.num("neigh-w", 0.25) };
        g2p::phone_phrase(text, tokens, m, args.get("langs").unwrap_or("de,en"))
    } else {
        g2p::char_phrase(text, tokens)
    }
}

fn spot_cfg(args: &Args, frame_shift: f64) -> SpotConfig {
    SpotConfig { tail: (args.num("tail", 0.12f64) / frame_shift).round() as usize, alpha: args.num("alpha", 1.0), ins: args.num("ins", 0.0), del: args.num("del", 0.0), peak_floor: args.num("peak", 0.0), word_min: args.flag("word-min") }
}

/// Live detector: one phrase (or several, joined with `;`), hits carry the
/// best confidence of any phrase.
pub struct AsrDet {
    ctc: ChunkedCtc,
    spotters: Vec<Spotter>,
    em: Emissions,
    frames: Vec<Frame>,
}

impl AsrDet {
    pub fn new(args: &Args) -> Result<Self> {
        let model = CtcModel::load(&PathBuf::from(args.req("model")?), SessionOpts::default())?;
        let em = emissions(&model.tokens, model.blank, model.sep);
        let cfg = spot_cfg(args, model.frame_shift);
        let spotters = args.req("phrase")?.split(';').map(|p| Spotter::new(build_phrase(p, &model.tokens, args), cfg)).collect();
        Ok(Self { ctc: ChunkedCtc::new(model, chunk_cfg(args)), spotters, em, frames: Vec::new() })
    }
}

impl Detector for AsrDet {
    fn push(&mut self, samples: &[f32], pos: usize, out: &mut Vec<Hit>) -> Result<()> {
        self.ctc.push(samples, pos, &mut self.frames)?;
        for f in self.frames.drain(..) {
            for sp in &mut self.spotters {
                if f.region_start {
                    sp.reset();
                }
                if let Some(d) = sp.step(&f.logp, &self.em)
                    && d.conf >= 0.05
                {
                    out.push(Hit { at: f.avail, score: d.conf });
                }
            }
        }
        Ok(())
    }
    fn name(&self) -> String {
        "ctc".into()
    }
}

/// Writes every posterior frame to disk: centre u32, avail u32, flags u8,
/// then one byte per token = round(-logp * 10), capped at 255.
pub struct Recorder {
    pub ctc: ChunkedCtc,
    w: BufWriter<File>,
    frames: Vec<Frame>,
    pub count: usize,
}

impl Detector for Recorder {
    fn push(&mut self, samples: &[f32], pos: usize, _: &mut Vec<Hit>) -> Result<()> {
        self.ctc.push(samples, pos, &mut self.frames)?;
        for f in self.frames.drain(..) {
            self.w.write_all(&(f.center as u32).to_le_bytes())?;
            self.w.write_all(&(f.avail as u32).to_le_bytes())?;
            self.w.write_all(&[f.region_start as u8])?;
            let q: Vec<u8> = f.logp.iter().map(|&l| (-l * 10.0).round().clamp(0.0, 255.0) as u8).collect();
            self.w.write_all(&q)?;
            self.count += 1;
        }
        Ok(())
    }
    fn name(&self) -> String {
        "record".into()
    }
}

/// `asr-dump --model <dir> (--pos <stream.wav> | --list <playlist>) --out <base>`
pub fn dump(args: &Args) -> Result<()> {
    if let Some(pk) = args.get("parakeet") {
        return text_dump(args, Path::new(pk));
    }
    let model_dir = PathBuf::from(args.req("model")?);
    let model = CtcModel::load(&model_dir, SessionOpts::default())?;
    let (tokens, frame_shift) = (model.tokens.clone(), model.frame_shift);
    let base = PathBuf::from(args.req("out")?);
    if let Some(d) = base.parent() {
        std::fs::create_dir_all(d)?;
    }
    let rec = Recorder { ctc: ChunkedCtc::new(model, chunk_cfg(args)), w: BufWriter::new(File::create(base.with_extension("bin"))?), frames: Vec::new(), count: 0 };
    let mut det = Gated::new(rec, args)?;
    let (files, events) = sources(args)?;
    let stamp = sys::cpu_stamp();
    let mut pos = 0usize;
    let mut starts = Vec::new();
    let mut hits = Vec::new();
    for f in &files {
        let wav = load_wav(f)?;
        starts.push(json!([pos, f.file_name().unwrap().to_string_lossy()]));
        for block in wav.chunks(16_000) {
            det.push(block, pos, &mut hits)?;
            pos += block.len();
        }
    }
    let cpu = sys::cpu_since(stamp);
    det.inner.w.flush()?;
    let (open, openings) = det.gate().unwrap_or((0, 0));
    let meta = json!({
        "model": model_dir.display().to_string(),
        "tokens": tokens,
        "frame_shift": frame_shift,
        "chunk": {"hop": args.num("hop", 0.4), "left": args.num("left", 0.8), "right": args.num("right", 0.3)},
        "frames": det.inner.count,
        "total_samples": pos,
        "hours": pos as f64 / SR / 3600.0,
        "files": starts,
        "events": events.map(|p| p.display().to_string()),
        "cpu_s": cpu.own_cpu_s,
        "rtf": cpu.own_cpu_s / (pos as f64 / SR),
        "windows": det.inner.ctc.windows,
        "window_audio_s": det.inner.ctc.audio_in_windows as f64 / SR,
        "gate_open_pct": 100.0 * open as f64 / pos.max(1) as f64,
        "openings": openings,
        "mem": sys::mem(),
    });
    std::fs::write(base.with_extension("json"), serde_json::to_string_pretty(&meta)?)?;
    println!("{} frames, {:.2} h, cpu {:.0} s (rtf {:.4}), gate {:.0} %", det.inner.count, pos as f64 / SR / 3600.0, cpu.own_cpu_s, cpu.own_cpu_s / (pos as f64 / SR), 100.0 * open as f64 / pos.max(1) as f64);
    Ok(())
}

/// Parakeet transcripts of each gated region (pieces of at most 10 s).
pub struct Transcriber {
    pk: wakeword::parakeet::Parakeet,
    buf: Vec<f32>,
    buf_pos: usize,
    max: usize,
    /// Audio carried over into the next piece when a long region is cut, so
    /// a phrase on the cut is whole in one of the two pieces.
    overlap: usize,
    w: BufWriter<File>,
    pub pieces: usize,
}

impl Transcriber {
    pub fn flush(&mut self) -> Result<()> {
        self.flush_keep(0)
    }

    fn flush_keep(&mut self, keep: usize) -> Result<()> {
        if self.buf.len() >= 4800 {
            let words = self.pk.transcribe(&self.buf)?;
            let p = self.buf_pos as f64;
            let line = json!({
                "a": self.buf_pos,
                "b": self.buf_pos + self.buf.len(),
                "words": words.iter().map(|w| json!([w.text, (p + w.start * SR) as usize, (p + w.end * SR) as usize])).collect::<Vec<_>>(),
            });
            writeln!(self.w, "{line}")?;
            self.pieces += 1;
        }
        let drop = self.buf.len().saturating_sub(keep);
        self.buf_pos += drop;
        self.buf.drain(..drop);
        Ok(())
    }
}

impl Detector for Transcriber {
    fn push(&mut self, samples: &[f32], pos: usize, _: &mut Vec<Hit>) -> Result<()> {
        if pos != self.buf_pos + self.buf.len() {
            self.flush()?;
            self.buf_pos = pos;
        }
        self.buf.extend_from_slice(samples);
        if self.buf.len() >= self.max {
            self.flush_keep(self.overlap)?;
        }
        Ok(())
    }
    fn name(&self) -> String {
        "parakeet".into()
    }
}

/// `asr-dump --parakeet <dir> ...`: transcripts instead of posteriors.
fn text_dump(args: &Args, pk_dir: &Path) -> Result<()> {
    let pk = wakeword::parakeet::Parakeet::load(pk_dir, args.num("threads", 1usize))?;
    let base = PathBuf::from(args.req("out")?);
    if let Some(d) = base.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tr = Transcriber { pk, buf: Vec::new(), buf_pos: 0, max: (args.num("max-piece", 10.0f64) * SR) as usize, overlap: (args.num("overlap", 3.0f64) * SR) as usize, w: BufWriter::new(File::create(base.with_extension("jsonl"))?), pieces: 0 };
    let mut det = Gated::new(tr, args)?;
    let (files, events) = sources(args)?;
    let stamp = sys::cpu_stamp();
    let mut pos = 0usize;
    let mut starts = Vec::new();
    let mut hits = Vec::new();
    for f in &files {
        let wav = load_wav(f)?;
        starts.push(json!([pos, f.file_name().unwrap().to_string_lossy()]));
        for block in wav.chunks(16_000) {
            det.push(block, pos, &mut hits)?;
            pos += block.len();
        }
    }
    det.inner.flush()?;
    det.inner.w.flush()?;
    let cpu = sys::cpu_since(stamp);
    let (open, openings) = det.gate().unwrap_or((0, 0));
    let meta = json!({
        "model": pk_dir.display().to_string(),
        "kind": "text",
        "total_samples": pos,
        "hours": pos as f64 / SR / 3600.0,
        "files": starts,
        "events": events.map(|p| p.display().to_string()),
        "cpu_s": cpu.own_cpu_s,
        "rtf": cpu.own_cpu_s / (pos as f64 / SR),
        "pieces": det.inner.pieces,
        "gate_open_pct": 100.0 * open as f64 / pos.max(1) as f64,
        "openings": openings,
        "mem": sys::mem(),
    });
    std::fs::write(base.with_extension("json"), serde_json::to_string_pretty(&meta)?)?;
    println!("{} pieces, {:.2} h, cpu {:.0} s (rtf {:.4})", det.inner.pieces, pos as f64 / SR / 3600.0, cpu.own_cpu_s, cpu.own_cpu_s / (pos as f64 / SR));
    Ok(())
}

pub(crate) fn sources(args: &Args) -> Result<(Vec<PathBuf>, Option<PathBuf>)> {
    Ok(match (args.get("pos"), args.get("list")) {
        (Some(p), _) => (vec![PathBuf::from(p)], Some(PathBuf::from(p).with_extension("json"))),
        (_, Some(l)) => (read_playlist(Path::new(l))?, None),
        _ => anyhow::bail!("--pos or --list"),
    })
}

struct TextPiece {
    b: usize,
    words: Vec<(String, usize, usize)>,
}

struct TextDump {
    hours: f64,
    files: Vec<(usize, String)>,
    events: Option<String>,
    pieces: Vec<TextPiece>,
    meta: Value,
}

impl TextDump {
    fn load(base: &Path) -> Result<Self> {
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(base.with_extension("json"))?)?;
        let mut pieces = Vec::new();
        for line in std::fs::read_to_string(base.with_extension("jsonl"))?.lines() {
            let v: Value = serde_json::from_str(line)?;
            let words = v["words"].as_array().unwrap().iter().map(|w| (w[0].as_str().unwrap().to_string(), w[1].as_u64().unwrap() as usize, w[2].as_u64().unwrap() as usize)).collect();
            pieces.push(TextPiece { b: v["b"].as_u64().unwrap() as usize, words });
        }
        let files = meta["files"].as_array().map(|a| a.iter().map(|x| (x[0].as_u64().unwrap() as usize, x[1].as_str().unwrap().to_string())).collect()).unwrap_or_default();
        Ok(Self { hours: meta["hours"].as_f64().unwrap(), files, events: meta["events"].as_str().map(String::from), pieces, meta })
    }
}

enum Source {
    Ctc(Dump),
    Text(TextDump),
}

impl Source {
    fn load(base: &Path) -> Result<Self> {
        Ok(if base.with_extension("jsonl").is_file() { Source::Text(TextDump::load(base)?) } else { Source::Ctc(Dump::load(base)?) })
    }
    fn hours(&self) -> f64 {
        match self {
            Source::Ctc(d) => d.hours,
            Source::Text(d) => d.hours,
        }
    }
    fn events(&self) -> Option<&String> {
        match self {
            Source::Ctc(d) => d.events.as_ref(),
            Source::Text(d) => d.events.as_ref(),
        }
    }
    fn files(&self) -> &[(usize, String)] {
        match self {
            Source::Ctc(d) => &d.files,
            Source::Text(d) => &d.files,
        }
    }
    fn meta(&self) -> &Value {
        match self {
            Source::Ctc(d) => &d.meta,
            Source::Text(d) => &d.meta,
        }
    }
    fn variants(&self, text: &str, args: &Args) -> Vec<String> {
        match self {
            Source::Ctc(d) => build_phrase(text, &d.tokens, args).variants.iter().map(|v| v.label.clone()).collect(),
            Source::Text(_) => vec![if args.flag("phonetic") { normalize_koelner(text) } else { g2p::letters(text) }],
        }
    }
    fn detect(&self, text: &str, args: &Args, min_conf: f32) -> Vec<Det> {
        match self {
            Source::Ctc(d) => spot(d, &build_phrase(text, &d.tokens, args), args, min_conf),
            Source::Text(d) => {
                let phonetic = args.flag("phonetic");
                d.pieces
                    .iter()
                    .filter_map(|p| {
                        let words: Vec<String> = p.words.iter().map(|w| w.0.clone()).collect();
                        let (sim, i, j) = g2p::text_match(text, &words, phonetic);
                        (sim >= min_conf && !words.is_empty()).then(|| Det { at: p.b, conf: sim, peak: 1.0, t0: p.words[i].1.min(p.words[j].1) })
                    })
                    .collect()
            }
        }
    }
    /// What the recogniser heard around a sample range.
    fn heard(&self, a: usize, b: usize) -> String {
        match self {
            Source::Ctc(d) => {
                let i = d.center.partition_point(|&c| (c as usize) < a);
                let j = d.center.partition_point(|&c| (c as usize) < b);
                d.greedy(i, j)
            }
            Source::Text(d) => d
                .pieces
                .iter()
                .flat_map(|p| p.words.iter())
                .filter(|w| w.2 >= a && w.1 <= b)
                .map(|w| w.0.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
    fn is_text(&self) -> bool {
        matches!(self, Source::Text(_))
    }
}

fn normalize_koelner(text: &str) -> String {
    g2p::normalize_words(text).iter().map(|w| g2p::koelner(w)).collect::<Vec<_>>().join(" ")
}

pub(crate) struct Dump {
    pub(crate) tokens: Vec<String>,
    frame_shift: f64,
    pub(crate) hours: f64,
    files: Vec<(usize, String)>,
    events: Option<String>,
    center: Vec<u32>,
    avail: Vec<u32>,
    region: Vec<bool>,
    q: Vec<u8>,
    meta: Value,
}

impl Dump {
    pub(crate) fn load(base: &Path) -> Result<Self> {
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(base.with_extension("json")).with_context(|| format!("{}", base.display()))?)?;
        let tokens: Vec<String> = serde_json::from_value(meta["tokens"].clone())?;
        let v = tokens.len();
        let mut bytes = Vec::new();
        BufReader::new(File::open(base.with_extension("bin"))?).read_to_end(&mut bytes)?;
        let rec = 9 + v;
        let n = bytes.len() / rec;
        let (mut center, mut avail, mut region, mut q) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n * v));
        for r in bytes.chunks_exact(rec) {
            center.push(u32::from_le_bytes(r[0..4].try_into().unwrap()));
            avail.push(u32::from_le_bytes(r[4..8].try_into().unwrap()));
            region.push(r[8] != 0);
            q.extend_from_slice(&r[9..]);
        }
        // `WAKEWORD_CLAMP=n`: posteriors below -n/10 nats stored as -n/10, which
        // makes a shipped calibration corpus compress ~10x.
        if let Some(c) = std::env::var("WAKEWORD_CLAMP").ok().and_then(|s| s.parse::<u8>().ok()) {
            q.iter_mut().for_each(|b| *b = (*b).min(c));
        }
        // `WAKEWORD_SPARSE=k`: keep only the k best tokens per frame, the rest
        // at the k-th value, to test whether a shipped calibration corpus can
        // be stored sparsely.
        if let Some(k) = std::env::var("WAKEWORD_SPARSE").ok().and_then(|s| s.parse::<usize>().ok()).filter(|&k| k > 0 && k < v) {
            for row in q.chunks_exact_mut(v) {
                let mut sorted: Vec<u8> = row.to_vec();
                sorted.sort_unstable();
                let floor = sorted[k - 1];
                for b in row.iter_mut() {
                    if *b > floor {
                        *b = floor;
                    }
                }
            }
        }
        let files = meta["files"].as_array().map(|a| a.iter().map(|x| (x[0].as_u64().unwrap() as usize, x[1].as_str().unwrap().to_string())).collect()).unwrap_or_default();
        Ok(Self {
            tokens,
            frame_shift: meta["frame_shift"].as_f64().unwrap(),
            hours: meta["hours"].as_f64().unwrap(),
            files,
            events: meta["events"].as_str().map(String::from),
            center,
            avail,
            region,
            q,
            meta,
        })
    }
    fn logp(&self, i: usize, out: &mut [f32]) {
        let v = self.tokens.len();
        for (o, &b) in out.iter_mut().zip(&self.q[i * v..(i + 1) * v]) {
            *o = -(b as f32) / 10.0;
        }
    }
    fn greedy(&self, a: usize, b: usize) -> String {
        let v = self.tokens.len();
        let mut s = String::new();
        let mut prev = usize::MAX;
        let mut row = vec![0f32; v];
        for i in a..b.min(self.center.len()) {
            self.logp(i, &mut row);
            let k = argmax(&row);
            if k != prev && k != 0 {
                s.push_str(&self.tokens[k].replace('\u{2581}', " "));
            }
            prev = k;
        }
        s.trim().to_string()
    }
}

/// A completed match: when it was available, its confidence, and the frame
/// span (start, end) for logging.
#[derive(Clone, Copy)]
pub(crate) struct Det {
    pub(crate) at: usize,
    pub(crate) conf: f32,
    pub(crate) peak: f32,
    /// Sample position where the matched phrase starts.
    pub(crate) t0: usize,
}

pub(crate) fn spot(d: &Dump, phrase: &Phrase, args: &Args, min_conf: f32) -> Vec<Det> {
    let blank = d.tokens.iter().position(|t| t == "<blk>" || t == "<blank>").unwrap_or(0);
    let sep = d.tokens.iter().position(|t| t == "\u{2581}");
    let em = emissions(&d.tokens, blank, sep);
    let mut sp = Spotter::new(phrase.clone(), spot_cfg(args, d.frame_shift));
    let mut row = vec![0f32; d.tokens.len()];
    let mut out = Vec::new();
    let mut region_first = 0usize;
    for i in 0..d.center.len() {
        if d.region[i] {
            sp.reset();
            region_first = i;
        }
        d.logp(i, &mut row);
        if let Some(x) = sp.step(&row, &em)
            && x.conf >= min_conf
        {
            // Spotter frames count from its creation; map back to dump index.
            let start = (x.start as usize).max(region_first);
            out.push(Det { at: d.avail[i] as usize, conf: x.conf, peak: x.peak, t0: d.center[start] as usize });
        }
    }
    out
}

#[derive(Deserialize)]
pub(crate) struct EventFile {
    pub(crate) events: Vec<Event>,
}
#[derive(Deserialize, Clone)]
pub(crate) struct Event {
    pub(crate) start: usize,
    pub(crate) end: usize,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
}

pub(crate) fn triggers(dets: &[Det], th: f32, debounce: usize) -> Vec<Det> {
    let mut out: Vec<Det> = Vec::new();
    let mut last: Option<usize> = None;
    for d in dets {
        if d.conf >= th && last.is_none_or(|l| d.at > l + debounce) {
            out.push(*d);
        }
        if d.conf >= th {
            last = Some(d.at);
        }
    }
    out
}

pub(crate) fn quantile(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// `asr-eval --dumps <dir> --phrases "jarvis=Hey Jarvis;pilo=Hey Pilo" --neg mls,noise,fleurs`
pub fn eval(args: &Args) -> Result<()> {
    let dir = PathBuf::from(args.req("dumps")?);
    let thresholds: Vec<f32> = args.get("thresholds").unwrap_or("0.3,0.4,0.5,0.6,0.7,0.8").split(',').map(|s| s.parse().unwrap()).collect();
    let min_th = thresholds.iter().copied().fold(1.0f32, f32::min).min(0.2);
    let slack = (args.num("slack", 1.5f64) * SR) as usize;
    let debounce = (args.num("debounce", 2.0f64) * SR) as usize;
    let negs: Vec<(String, Source)> = args
        .get("neg")
        .unwrap_or("mls,noise,fleurs")
        .split(',')
        .filter(|n| dir.join(format!("{n}.json")).is_file())
        .map(|n| Ok((n.to_string(), Source::load(&dir.join(n))?)))
        .collect::<Result<_>>()?;
    // A positive counts when the detection belongs to the event: CTC hits by
    // the time they fire (like `eval`), transcript hits by the matched words.
    let belongs = |src: &Source, h: &Det, e: &Event| -> bool {
        if src.is_text() {
            h.t0 + 8000 >= e.start && h.t0 <= e.end + 8000
        } else {
            h.at >= e.start && h.at <= e.end + slack
        }
    };
    let mut report = json!({"args": args.kv, "flags": args.flags, "phrases": {}});
    for spec in args.req("phrases")?.split(';') {
        let (key, text) = spec.split_once('=').unwrap_or(("", spec));
        let mut pr = json!({"text": text});
        let mut variants = None;
        let pos_base = dir.join(format!("pos_{key}"));
        if !key.is_empty() && pos_base.with_extension("json").is_file() {
            let d = Source::load(&pos_base)?;
            variants = Some(d.variants(text, args));
            let ev: EventFile = serde_json::from_str(&std::fs::read_to_string(d.events().context("events")?)?)?;
            let dets = d.detect(text, args, min_th);
            let mut per_th = Vec::new();
            for &th in &thresholds {
                let mut groups: BTreeMap<String, (usize, usize)> = BTreeMap::new();
                let mut lat = Vec::new();
                let mut found = 0;
                for e in &ev.events {
                    let hit = dets.iter().find(|h| h.conf >= th && belongs(&d, h, e));
                    if let Some(h) = hit {
                        found += 1;
                        lat.push((h.at as f64 - e.end as f64) / SR * 1000.0);
                    }
                    let mut keys: Vec<String> = e.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    // The headline group: German and English Windows voices.
                    if e.labels.get("src").map(String::as_str) == Some("win") && matches!(e.labels.get("lang").map(String::as_str), Some("de" | "en")) {
                        keys.push("win_de_en".into());
                    }
                    for k in keys {
                        let g = groups.entry(k).or_default();
                        g.1 += 1;
                        if hit.is_some() {
                            g.0 += 1;
                        }
                    }
                }
                let extra = triggers(&dets, th, debounce).iter().filter(|t| !ev.events.iter().any(|e| belongs(&d, t, e))).count();
                per_th.push(json!({
                    "threshold": th,
                    "recall": found as f64 / ev.events.len() as f64,
                    "found": found,
                    "events": ev.events.len(),
                    "latency_ms_p50": quantile(&mut lat.clone(), 0.5),
                    "latency_ms_p90": quantile(&mut lat, 0.9),
                    "extra_triggers": extra,
                    "groups": groups.iter().map(|(k, (a, n))| (k.clone(), json!({"recall": *a as f64 / *n as f64, "n": n}))).collect::<BTreeMap<_, _>>(),
                }));
            }
            // Per-event best confidence and what the model heard, for analysis.
            let per_event: Vec<Value> = ev
                .events
                .iter()
                .map(|e| {
                    let best = dets.iter().filter(|h| belongs(&d, h, e)).max_by(|a, b| a.conf.total_cmp(&b.conf));
                    json!({"labels": e.labels, "max": best.map(|b| b.conf).unwrap_or(0.0), "peak": best.map(|b| b.peak), "heard": d.heard(e.start.saturating_sub(4000), e.end + 4000)})
                })
                .collect();
            pr["positives"] = json!({"rtf": d.meta()["rtf"], "per_threshold": per_th, "per_event": per_event});
        }
        let conf_base = dir.join(format!("conf_{key}"));
        if !key.is_empty() && conf_base.with_extension("json").is_file() {
            let d = Source::load(&conf_base)?;
            let ev: EventFile = serde_json::from_str(&std::fs::read_to_string(d.events().context("events")?)?)?;
            let dets = d.detect(text, args, min_th);
            let mut per_th = Vec::new();
            for &th in &thresholds {
                let mut by_phrase: BTreeMap<String, usize> = BTreeMap::new();
                let mut n = 0;
                for e in &ev.events {
                    if dets.iter().any(|h| h.conf >= th && belongs(&d, h, e)) {
                        n += 1;
                        *by_phrase.entry(e.labels["phrase"].clone()).or_default() += 1;
                    }
                }
                per_th.push(json!({"threshold": th, "accepted": n, "of": ev.events.len(), "by_phrase": by_phrase}));
            }
            pr["confusables"] = json!(per_th);
        }
        let mut nj = Vec::new();
        for (name, d) in &negs {
            if variants.is_none() {
                variants = Some(d.variants(text, args));
            }
            let dets = d.detect(text, args, min_th);
            let mut per_th = Vec::new();
            for &th in &thresholds {
                let t = triggers(&dets, th, debounce);
                let examples: Vec<Value> = t
                    .iter()
                    .take(12)
                    .map(|x| {
                        let files = d.files();
                        let i = files.partition_point(|(p, _)| *p <= x.t0).saturating_sub(1);
                        let (p, f) = &files[i];
                        json!({"file": f, "t": ((x.t0 - p) as f64 / SR * 100.0).round() / 100.0, "conf": x.conf, "peak": x.peak, "heard": d.heard(x.t0.saturating_sub(3200), x.t0 + 24000)})
                    })
                    .collect();
                // Halves by position, to calibrate on one and test on the other.
                let half = d.meta()["total_samples"].as_u64().unwrap_or(0) as usize / 2;
                let first = t.iter().filter(|x| x.t0 < half).count();
                per_th.push(json!({"threshold": th, "false_accepts": t.len(), "per_hour": t.len() as f64 / d.hours(), "first_half": first, "second_half": t.len() - first, "examples": examples}));
            }
            let mut top: Vec<f32> = dets.iter().map(|x| x.conf).collect();
            top.sort_by(|a, b| b.total_cmp(a));
            top.truncate(10);
            nj.push(json!({"name": name, "hours": d.hours(), "rtf": d.meta()["rtf"], "gate_open_pct": d.meta()["gate_open_pct"], "top": top, "per_threshold": per_th}));
        }
        pr["negatives"] = json!(nj);
        pr["variants"] = json!(variants);
        report["phrases"][key] = pr;
    }
    let text = serde_json::to_string_pretty(&report)?;
    if let Some(out) = args.get("out") {
        if let Some(d) = Path::new(out).parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(out, &text)?;
    }
    summary(&report, &thresholds);
    Ok(())
}

fn summary(r: &Value, thresholds: &[f32]) {
    for (key, p) in r["phrases"].as_object().unwrap() {
        println!("== {key} \"{}\" {}", p["text"].as_str().unwrap_or(""), p["variants"]);
        for (i, th) in thresholds.iter().enumerate() {
            let mut line = format!("  th {th:.2}:");
            if let Some(pos) = p.get("positives") {
                let t = &pos["per_threshold"][i];
                let g = |k: &str| t["groups"].get(k).map(|x| x["recall"].as_f64().unwrap() * 100.0).unwrap_or(f64::NAN);
                line += &format!(
                    " recall {:.1} % (de+en win {:.1}, de {:.1}, en {:.1}, piper {:.1}) lat {:.0}/{:.0} ms extra {}",
                    t["recall"].as_f64().unwrap() * 100.0,
                    g("win_de_en"),
                    g("lang=de"),
                    g("lang=en"),
                    g("src=piper"),
                    t["latency_ms_p50"].as_f64().unwrap_or(f64::NAN),
                    t["latency_ms_p90"].as_f64().unwrap_or(f64::NAN),
                    t["extra_triggers"]
                );
            }
            if let Some(c) = p.get("confusables") {
                line += &format!(" | conf {}/{}", c[i]["accepted"], c[i]["of"]);
            }
            for n in p["negatives"].as_array().unwrap() {
                let t = &n["per_threshold"][i];
                line += &format!(" | {} {} ({:.2}/h)", n["name"].as_str().unwrap(), t["false_accepts"], t["per_hour"].as_f64().unwrap());
            }
            println!("{line}");
        }
    }
}

/// `asr-debug --dump <base> --phrase <text> [--events 0,5,9]`: per slot, the
/// highest class posterior anywhere around the event, to see which part of
/// a pronunciation the model never produces.
pub fn debug(args: &Args) -> Result<()> {
    let d = Dump::load(Path::new(args.req("dump")?))?;
    let phrase = build_phrase(args.req("phrase")?, &d.tokens, args);
    let ev: EventFile = serde_json::from_str(&std::fs::read_to_string(d.events.as_ref().context("events")?)?)?;
    let idx: Vec<usize> = args.get("events").unwrap_or("0,1,2,3,4,5").split(',').map(|s| s.parse().unwrap()).collect();
    let mut row = vec![0f32; d.tokens.len()];
    for &k in &idx {
        let e = &ev.events[k];
        let a = d.center.partition_point(|&c| (c as usize) < e.start.saturating_sub(3200));
        let b = d.center.partition_point(|&c| (c as usize) < e.end + 3200);
        println!("event {k} {:?}\n  heard: {}", e.labels, d.greedy(a, b));
        for v in &phrase.variants {
            let mut line = format!("  {:28}", v.label);
            for s in &v.slots {
                let mut best = 0f32;
                for i in a..b {
                    d.logp(i, &mut row);
                    let p: f32 = s.tokens.iter().zip(&s.weights).map(|(&t, &w)| row[t].exp() * w).sum();
                    best = best.max(p);
                }
                line += &format!(" {}{:.2}", d.tokens[s.tokens[0]], best);
            }
            println!("{line}");
        }
    }
    Ok(())
}

impl Dump {
    /// Greedy phones between two sample positions, without blank and
    /// ignorable tokens (what an enrollment recording "sounds like").
    fn phones(&self, a: usize, b: usize) -> Vec<String> {
        let ign: Vec<usize> = g2p::IGNORABLE.iter().filter_map(|s| self.tokens.iter().position(|t| t == s)).collect();
        let i = self.center.partition_point(|&c| (c as usize) < a);
        let j = self.center.partition_point(|&c| (c as usize) < b);
        let mut row = vec![0f32; self.tokens.len()];
        let mut out = Vec::new();
        let mut prev = usize::MAX;
        for f in i..j {
            self.logp(f, &mut row);
            let k = argmax(&row);
            if k != prev && k != 0 && !ign.contains(&k) {
                out.push(self.tokens[k].clone());
            }
            prev = k;
        }
        out
    }
}

/// `asr-eval-enroll --dumps <dir> --phrases "lumo=Okay Lumo" [--enroll-only]`:
/// per Windows voice (de/en), the phrase plus three enrollment takes of that
/// voice (clean, normal rate, three pitches) decoded by the model; recall on
/// the voice's other takes, false accepts with that voice's phrase.
pub fn eval_enroll(args: &Args) -> Result<()> {
    let dir = PathBuf::from(args.req("dumps")?);
    let thresholds: Vec<f32> = args.get("thresholds").unwrap_or("0.3,0.4,0.5,0.6,0.7").split(',').map(|s| s.parse().unwrap()).collect();
    let min_th = thresholds.iter().copied().fold(1.0f32, f32::min);
    let slack = (args.num("slack", 1.5f64) * SR) as usize;
    let debounce = (args.num("debounce", 2.0f64) * SR) as usize;
    let negs: Vec<(String, Dump)> = args.get("neg").unwrap_or("mls,noise,fleurs").split(',').filter(|n| dir.join(format!("{n}.json")).is_file()).map(|n| Ok((n.to_string(), Dump::load(&dir.join(n))?))).collect::<Result<_>>()?;
    let m = g2p::MatchOpts { class_w: args.num("class-w", 0.6), neigh_w: args.num("neigh-w", 0.25) };
    let mut report = json!({"args": args.kv, "flags": args.flags, "phrases": {}});
    for spec in args.req("phrases")?.split(';') {
        let (key, text) = spec.split_once('=').context("key=text")?;
        let d = Dump::load(&dir.join(format!("pos_{key}")))?;
        let ev: EventFile = serde_json::from_str(&std::fs::read_to_string(d.events.as_ref().context("events")?)?)?;
        let voices: Vec<String> = {
            let mut v: Vec<String> = ev.events.iter().filter(|e| e.labels.get("src").map(String::as_str) == Some("win") && matches!(e.labels.get("lang").map(String::as_str), Some("de" | "en"))).map(|e| e.labels["voice"].clone()).collect();
            v.sort();
            v.dedup();
            v
        };
        let mut per_voice = Vec::new();
        // found / events / false accepts per threshold, summed over voices.
        let mut tot = vec![(0usize, 0usize, BTreeMap::<String, usize>::new()); thresholds.len()];
        for voice in &voices {
            let enroll: Vec<&Event> = ev.events.iter().filter(|e| e.labels.get("voice") == Some(voice) && e.labels.get("cond").map(String::as_str) == Some("clean") && e.labels.get("rate").map(String::as_str) == Some("1.0")).collect();
            let mut phrase = build_phrase(text, &d.tokens, args);
            if args.flag("enroll-only") {
                phrase.variants.clear();
            }
            for (i, e) in enroll.iter().enumerate() {
                let heard = d.phones(e.start.saturating_sub(4800), e.end + 1600);
                phrase.variants.push(g2p::variant_from_heard(&format!("take{i}"), &heard, &d.tokens, m));
            }
            let test: Vec<&Event> = ev.events.iter().filter(|e| e.labels.get("voice") == Some(voice) && !enroll.iter().any(|x| x.start == e.start)).collect();
            let dets = spot(&d, &phrase, args, min_th);
            let neg_dets: Vec<(String, f64, Vec<Det>)> = negs.iter().map(|(n, nd)| (n.clone(), nd.hours, spot(nd, &phrase, args, min_th))).collect();
            let mut vj = Vec::new();
            for (ti, &th) in thresholds.iter().enumerate() {
                let found = test.iter().filter(|e| dets.iter().any(|h| h.conf >= th && h.at >= e.start && h.at <= e.end + slack)).count();
                tot[ti].0 += found;
                tot[ti].1 += test.len();
                let mut fa = json!({});
                for (n, hours, nd) in &neg_dets {
                    let c = triggers(nd, th, debounce).len();
                    *tot[ti].2.entry(n.clone()).or_default() += c;
                    fa[n] = json!(c as f64 / hours);
                }
                vj.push(json!({"threshold": th, "recall": found as f64 / test.len() as f64, "fa_per_hour": fa}));
            }
            per_voice.push(json!({"voice": voice, "variants": phrase.variants.iter().map(|v| v.label.clone()).collect::<Vec<_>>(), "per_threshold": vj}));
        }
        let summary: Vec<Value> = thresholds
            .iter()
            .zip(&tot)
            .map(|(th, (f, n, fa))| {
                let fa: BTreeMap<String, f64> = fa.iter().map(|(k, c)| (k.clone(), *c as f64 / (negs.iter().find(|x| &x.0 == k).unwrap().1.hours * voices.len() as f64))).collect();
                json!({"threshold": th, "recall": *f as f64 / *n as f64, "fa_per_hour": fa})
            })
            .collect();
        for s in &summary {
            println!("{key} th {:.3}: recall {:.1} % fa/h {}", s["threshold"].as_f64().unwrap(), s["recall"].as_f64().unwrap() * 100.0, s["fa_per_hour"]);
        }
        report["phrases"][key] = json!({"text": text, "voices": per_voice, "summary": summary});
    }
    if let Some(out) = args.get("out") {
        std::fs::write(out, serde_json::to_string_pretty(&report)?)?;
    }
    Ok(())
}
