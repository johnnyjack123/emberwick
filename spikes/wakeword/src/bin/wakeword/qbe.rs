//! Query by example: the user records the wake word a few times, and the
//! detector compares live audio against those recordings. Features are
//! openWakeWord's front end (Google `speech_embedding`, 96 dims per 80 ms,
//! Apache 2.0); comparison is subsequence DTW on cosine distance, the way
//! Snips' personal wake word and Rhasspy Raven work.
//!
//! `qbe-dump` stores the embeddings of a stream once; `qbe-eval` enrolls each
//! Windows voice with a few of its own takes and measures the rest, other
//! voices, confusables and negatives. With `--zipa <dir>` it also measures
//! the combination: the typed phrase (ZIPA spotter) finds candidates, the
//! recordings must confirm them.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use wakeword::audio::load_wav;
use wakeword::oww::{CHUNK, EMB_DIM, Frontend};
use wakeword::ortrt::SessionOpts;
use wakeword::sys;

use crate::Args;
use crate::asr::{self, Det, Event, EventFile};

const SR: f64 = 16_000.0;

/// `qbe-dump (--pos <stream.wav> | --list <playlist>) --out <base>`: one
/// embedding per 80 ms chunk (f32), without a VAD gate. Embedding `k` ends at
/// sample `(k + 1) * 1280` of the concatenated input.
pub fn dump(args: &Args) -> Result<()> {
    let base = PathBuf::from(args.req("out")?);
    if let Some(d) = base.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut fe = Frontend::new(&crate::models_dir().join("oww"), SessionOpts::default())?;
    let (files, events) = asr::sources(args)?;
    let mut w = BufWriter::new(File::create(base.with_extension("bin"))?);
    let stamp = sys::cpu_stamp();
    let mut pos = 0usize;
    let mut n = 0usize;
    let mut starts = Vec::new();
    for f in &files {
        let wav = load_wav(f)?;
        starts.push(json!([pos, f.file_name().unwrap().to_string_lossy()]));
        for block in wav.chunks(16_000) {
            fe.push(block, |fe| {
                for v in fe.features(1) {
                    w.write_all(&v.to_le_bytes())?;
                }
                n += 1;
                Ok(())
            })?;
            pos += block.len();
        }
    }
    w.flush()?;
    let cpu = sys::cpu_since(stamp);
    let meta = json!({
        "dim": EMB_DIM, "hop": CHUNK, "frames": n, "total_samples": pos, "hours": pos as f64 / SR / 3600.0,
        "files": starts, "events": events.map(|p| p.display().to_string()),
        "cpu_s": cpu.own_cpu_s, "rtf": cpu.own_cpu_s / (pos as f64 / SR), "mem": sys::mem(),
    });
    std::fs::write(base.with_extension("json"), serde_json::to_string_pretty(&meta)?)?;
    println!("{n} embeddings, {:.2} h, rtf {:.4}", pos as f64 / SR / 3600.0, cpu.own_cpu_s / (pos as f64 / SR));
    Ok(())
}

struct Emb {
    n: usize,
    /// Row-major `[n][96]`, centred and L2-normalised by `prepare`.
    x: Vec<f32>,
    hours: f64,
    events: Option<String>,
}

impl Emb {
    fn load(base: &Path) -> Result<Self> {
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(base.with_extension("json")).with_context(|| base.display().to_string())?)?;
        let mut bytes = Vec::new();
        BufReader::new(File::open(base.with_extension("bin"))?).read_to_end(&mut bytes)?;
        let x: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        Ok(Self { n: x.len() / EMB_DIM, x, hours: meta["hours"].as_f64().unwrap(), events: meta["events"].as_str().map(String::from) })
    }
    fn row(&self, i: usize) -> &[f32] {
        &self.x[i * EMB_DIM..(i + 1) * EMB_DIM]
    }
    /// The raw embeddings are all positive-ish, so plain cosines are high
    /// for any two frames; subtracting the corpus mean spreads them out.
    fn prepare(&mut self, mean: Option<&[f32]>) {
        for r in self.x.as_chunks_mut::<EMB_DIM>().0 {
            if let Some(m) = mean {
                r.iter_mut().zip(m).for_each(|(v, m)| *v -= m);
            }
            let norm = r.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
            r.iter_mut().for_each(|v| *v /= norm);
        }
    }
    fn mean(&self) -> Vec<f32> {
        let mut m = vec![0f32; EMB_DIM];
        for r in self.x.as_chunks::<EMB_DIM>().0 {
            m.iter_mut().zip(r).for_each(|(a, b)| *a += b);
        }
        m.iter_mut().for_each(|a| *a /= self.n.max(1) as f32);
        m
    }
    /// Embeddings whose 80 ms chunk ends inside `[a, b)` samples.
    fn range(&self, a: usize, b: usize) -> std::ops::Range<usize> {
        let i = a.div_ceil(CHUNK).saturating_sub(1);
        let j = (b / CHUNK).min(self.n);
        i.min(j)..j
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Subsequence DTW of every template against the stream, free start and end
/// in the stream; returns, per stream frame, the best (lowest) mean path cost
/// of a template match ending there. Steps: diagonal, stream-only (template
/// frame held) and template-only; predecessors are chosen by mean cost so
/// long and short paths compare fairly.
fn dtw_scores(stream: &Emb, templates: &[Vec<f32>]) -> Vec<f32> {
    let mut best = vec![f32::INFINITY; stream.n];
    for t in templates {
        let l = t.len() / EMB_DIM;
        if l == 0 {
            continue;
        }
        let mut prev = vec![(f32::INFINITY, 0u32); l];
        let mut cur = vec![(f32::INFINITY, 0u32); l];
        for (i, b) in best.iter_mut().enumerate() {
            let y = stream.row(i);
            for j in 0..l {
                let c = 1.0 - dot(y, &t[j * EMB_DIM..(j + 1) * EMB_DIM]);
                let cand = |p: (f32, u32)| if p.1 == 0 { f32::INFINITY } else { (p.0 + c) / (p.1 + 1) as f32 };
                cur[j] = if j == 0 {
                    (c, 1)
                } else {
                    let opts = [prev[j - 1], prev[j], cur[j - 1]];
                    let k = (0..3).min_by(|&a, &b| cand(opts[a]).total_cmp(&cand(opts[b]))).unwrap();
                    (opts[k].0 + c, opts[k].1 + 1)
                };
            }
            let (s, n) = cur[l - 1];
            if n > 0 {
                *b = b.min(s / n as f32);
            }
            std::mem::swap(&mut prev, &mut cur);
        }
    }
    best
}

/// Detections from DTW scores: confidence `1 - cost`, one per frame above
/// `min_conf` (debounced later like every other engine).
fn dets_from(scores: &[f32], min_conf: f32, tmpl_frames: usize) -> Vec<Det> {
    scores
        .iter()
        .enumerate()
        .filter(|(_, s)| 1.0 - **s >= min_conf)
        .map(|(i, s)| {
            let at = (i + 1) * CHUNK;
            Det { at, conf: 1.0 - s, peak: 0.0, t0: at.saturating_sub(tmpl_frames * CHUNK) }
        })
        .collect()
}

/// Best DTW confidence for frames ending in `[a, b]` samples.
fn best_in(scores: &[f32], a: usize, b: usize) -> f32 {
    let i = (a / CHUNK).saturating_sub(1);
    let j = (b / CHUNK).min(scores.len());
    scores[i.min(j)..j].iter().map(|s| 1.0 - s).fold(f32::NEG_INFINITY, f32::max)
}

fn load_events(path: Option<&String>) -> Result<Vec<Event>> {
    let p = path.context("dump without events")?;
    let ev: EventFile = serde_json::from_str(&std::fs::read_to_string(p)?)?;
    Ok(ev.events)
}

/// Enrollment takes of one voice: its clean takes, normal rate first (the
/// three pitches), then the other rates at normal pitch.
fn enrollment<'a>(events: &'a [Event], voice: &str, takes: usize) -> Vec<&'a Event> {
    let mut clean: Vec<&Event> = events.iter().filter(|e| e.labels.get("voice").map(String::as_str) == Some(voice) && e.labels.get("cond").map(String::as_str) == Some("clean")).collect();
    let rank = |e: &Event| -> u8 {
        match (e.labels.get("rate").map(String::as_str), e.labels.get("pitch").map(String::as_str)) {
            (Some("1.0"), _) => 0,
            (_, Some("+0%")) => 1,
            _ => 2,
        }
    };
    clean.sort_by_key(|e| rank(e));
    clean.truncate(takes);
    clean
}

#[derive(Default, Clone)]
struct Tally {
    hit: usize,
    of: usize,
}

impl Tally {
    fn add(&mut self, hit: bool) {
        self.of += 1;
        self.hit += hit as usize;
    }
    fn pct(&self) -> f64 {
        100.0 * self.hit as f64 / self.of.max(1) as f64
    }
}

/// `qbe-eval --emb <dir> --phrases "lumo=Okay Lumo;…" [--takes 3] [--neg mls,noise,fleurs]
/// [--t-from 0.2 --t-to 0.3] [--center] [--zipa <dir> --text-th 0.15]`.
pub fn eval(args: &Args) -> Result<()> {
    let dir = PathBuf::from(args.req("emb")?);
    let takes = args.num("takes", 3.0f64) as usize;
    let thresholds: Vec<f32> = args.get("thresholds").unwrap_or("0.5,0.6,0.7,0.8").split(',').map(|s| s.parse().unwrap()).collect();
    let min_th = thresholds.iter().copied().fold(1.0f32, f32::min);
    let slack = (args.num("slack", 1.5f64) * SR) as usize;
    let debounce = (args.num("debounce", 2.0f64) * SR) as usize;
    let (t_from, t_to) = ((args.num("t-from", 0.2f64) * SR) as usize, (args.num("t-to", 0.3f64) * SR) as usize);
    let neg_names: Vec<String> = args.get("neg").unwrap_or("mls,noise,fleurs").split(',').filter(|n| dir.join(format!("{n}.json")).is_file()).map(String::from).collect();
    let mut negs: Vec<(String, Emb)> = neg_names.iter().map(|n| Ok((n.clone(), Emb::load(&dir.join(n))?))).collect::<Result<_>>()?;
    // Mean from the speech negatives: a stand-in for a corpus mean shipped
    // with the module.
    let mean = args.flag("center").then(|| negs.first().map(|(_, e)| e.mean())).flatten();
    negs.iter_mut().for_each(|(_, e)| e.prepare(mean.as_deref()));
    let zipa = args.get("zipa").map(PathBuf::from);
    let text_th = args.num("text-th", 0.15f64) as f32;
    let mut report = json!({"args": args.kv, "flags": args.flags, "phrases": {}});
    for spec in args.req("phrases")?.split(';') {
        let (key, text) = spec.split_once('=').context("key=text")?;
        let mut pos = Emb::load(&dir.join(format!("pos_{key}")))?;
        pos.prepare(mean.as_deref());
        let events = load_events(pos.events.as_ref())?;
        let mut conf = Emb::load(&dir.join(format!("conf_{key}"))).ok();
        if let Some(c) = conf.as_mut() {
            c.prepare(mean.as_deref());
        }
        let conf_events = conf.as_ref().map(|c| load_events(c.events.as_ref())).transpose()?.unwrap_or_default();
        // Text candidates from the ZIPA spotter (same sample positions).
        let text_dets = |name: &str| -> Result<Option<Vec<Det>>> {
            let Some(z) = &zipa else { return Ok(None) };
            let d = asr::Dump::load(&z.join(name))?;
            let phrase = asr::build_phrase(text, &d.tokens, args);
            Ok(Some(asr::spot(&d, &phrase, args, text_th)))
        };
        let pos_text = text_dets(&format!("pos_{key}"))?;
        let conf_text = if conf.is_some() { text_dets(&format!("conf_{key}"))? } else { None };
        let neg_text: Vec<Option<Vec<Det>>> = neg_names.iter().map(|n| text_dets(n)).collect::<Result<_>>()?;

        let mut voices: Vec<String> = events.iter().filter(|e| e.labels.get("src").map(String::as_str) == Some("win") && matches!(e.labels.get("lang").map(String::as_str), Some("de" | "en"))).map(|e| e.labels["voice"].clone()).collect();
        voices.sort();
        voices.dedup();
        let nt = thresholds.len();
        // Per threshold: [qbe, combined] tallies.
        let mut same = vec![[Tally::default(), Tally::default()]; nt];
        let mut other_deen = vec![[Tally::default(), Tally::default()]; nt];
        let mut other_rest = vec![[Tally::default(), Tally::default()]; nt];
        let mut conf_same = vec![[Tally::default(), Tally::default()]; nt];
        let mut conf_other = vec![[Tally::default(), Tally::default()]; nt];
        let mut fa: Vec<BTreeMap<String, [usize; 2]>> = vec![BTreeMap::new(); nt];
        // Latency after the phrase end, own voice only (ms).
        let mut lat: Vec<[Vec<f64>; 2]> = vec![[Vec::new(), Vec::new()]; nt];
        let mut per_voice = Vec::new();
        let lang = |e: &Event| e.labels.get("lang").cloned().unwrap_or_default();
        for voice in &voices {
            let enroll = enrollment(&events, voice, takes);
            let templates: Vec<Vec<f32>> = enroll
                .iter()
                .map(|e| {
                    let r = pos.range(e.start + t_from, e.end + t_to);
                    r.flat_map(|i| pos.row(i).to_vec()).collect()
                })
                .collect();
            let tmpl_frames = templates.iter().map(|t| t.len() / EMB_DIM).max().unwrap_or(0);
            let pos_scores = dtw_scores(&pos, &templates);
            let conf_scores = conf.as_ref().map(|c| dtw_scores(c, &templates));
            let neg_scores: Vec<Vec<f32>> = negs.iter().map(|(_, e)| dtw_scores(e, &templates)).collect();
            // Combined: a text candidate counts if the recordings confirm it
            // somewhere between the phrase start and the text detection.
            let combine = |text: &Option<Vec<Det>>, scores: &[f32]| -> Option<Vec<Det>> {
                text.as_ref().map(|ts| ts.iter().map(|d| Det { conf: best_in(scores, d.t0, d.at), ..*d }).collect())
            };
            let pos_comb = combine(&pos_text, &pos_scores);
            let conf_comb = conf_scores.as_ref().and_then(|s| combine(&conf_text, s));
            let pos_q = dets_from(&pos_scores, min_th, tmpl_frames);
            let conf_q = conf_scores.as_ref().map(|s| dets_from(s, min_th, tmpl_frames));
            let first = |dets: &[Det], th: f32, e: &Event| dets.iter().find(|h| h.conf >= th && h.at >= e.start && h.at <= e.end + slack).map(|h| (h.at as f64 - e.end as f64) / SR * 1000.0);
            let hit = |dets: &[Det], th: f32, e: &Event| first(dets, th, e).is_some();
            let mut vrow = Vec::new();
            for (ti, &th) in thresholds.iter().enumerate() {
                let mut same_v = Tally::default();
                for e in &events {
                    let is_enroll = enroll.iter().any(|x| x.start == e.start);
                    if is_enroll {
                        continue;
                    }
                    let q = hit(&pos_q, th, e);
                    let c = pos_comb.as_ref().is_some_and(|d| hit(d, th, e));
                    let own = e.labels.get("voice") == Some(voice);
                    let bucket = if own {
                        same_v.add(q);
                        if let Some(l) = first(&pos_q, th, e) {
                            lat[ti][0].push(l);
                        }
                        if let Some(l) = pos_comb.as_ref().and_then(|d| first(d, th, e)) {
                            lat[ti][1].push(l);
                        }
                        &mut same[ti]
                    } else if e.labels.get("src").map(String::as_str) == Some("win") && matches!(lang(e).as_str(), "de" | "en") {
                        &mut other_deen[ti]
                    } else {
                        &mut other_rest[ti]
                    };
                    bucket[0].add(q);
                    bucket[1].add(c);
                }
                if let Some(cq) = &conf_q {
                    for e in &conf_events {
                        let q = hit(cq, th, e);
                        let c = conf_comb.as_ref().is_some_and(|d| hit(d, th, e));
                        let b = if e.labels.get("voice") == Some(voice) { &mut conf_same[ti] } else { &mut conf_other[ti] };
                        b[0].add(q);
                        b[1].add(c);
                    }
                }
                for (ni, (name, _)) in negs.iter().enumerate() {
                    let q = asr::triggers(&dets_from(&neg_scores[ni], th, tmpl_frames), th, debounce).len();
                    let c = combine(&neg_text[ni], &neg_scores[ni]).map(|d| asr::triggers(&d, th, debounce).len()).unwrap_or(0);
                    let f = fa[ti].entry(name.clone()).or_default();
                    f[0] += q;
                    f[1] += c;
                }
                vrow.push(json!({"threshold": th, "same": same_v.pct()}));
            }
            per_voice.push(json!({"voice": voice, "template_frames": templates.iter().map(|t| t.len() / EMB_DIM).collect::<Vec<_>>(), "per_threshold": vrow}));
        }
        let hours: BTreeMap<String, f64> = negs.iter().map(|(n, e)| (n.clone(), e.hours * voices.len() as f64)).collect();
        let mut rows = Vec::new();
        for (ti, th) in thresholds.iter().enumerate() {
            let row = |k: usize| {
                json!({
                    "same_voice": same[ti][k].pct(), "other_de_en": other_deen[ti][k].pct(), "other_rest": other_rest[ti][k].pct(),
                    "conf_same_voice": [conf_same[ti][k].hit, conf_same[ti][k].of], "conf_other": [conf_other[ti][k].hit, conf_other[ti][k].of],
                    "fa_per_hour": fa[ti].iter().map(|(n, c)| (n.clone(), c[k] as f64 / hours[n])).collect::<BTreeMap<_, _>>(),
                    "fa": fa[ti].iter().map(|(n, c)| (n.clone(), c[k])).collect::<BTreeMap<_, _>>(),
                    "latency_ms_p50": asr::quantile(&mut lat[ti][k].clone(), 0.5),
                    "latency_ms_p90": asr::quantile(&mut lat[ti][k].clone(), 0.9),
                })
            };
            let q = row(0);
            println!(
                "{key} th {th:.3} qbe: same {:.1} % other de/en {:.1} % rest {:.1} % conf same {} other {} fa/h {}",
                q["same_voice"].as_f64().unwrap(),
                q["other_de_en"].as_f64().unwrap(),
                q["other_rest"].as_f64().unwrap(),
                q["conf_same_voice"],
                q["conf_other"],
                q["fa_per_hour"]
            );
            let mut r = json!({"threshold": th, "qbe": q});
            if zipa.is_some() {
                let c = row(1);
                println!(
                    "{key} th {th:.3} text+qbe: same {:.1} % other de/en {:.1} % rest {:.1} % conf same {} other {} fa/h {}",
                    c["same_voice"].as_f64().unwrap(),
                    c["other_de_en"].as_f64().unwrap(),
                    c["other_rest"].as_f64().unwrap(),
                    c["conf_same_voice"],
                    c["conf_other"],
                    c["fa_per_hour"]
                );
                r["combined"] = c;
            }
            rows.push(r);
        }
        report["phrases"][key] = json!({"text": text, "voices": per_voice, "neg_voice_hours": hours, "per_threshold": rows});
    }
    if let Some(out) = args.get("out") {
        std::fs::write(out, serde_json::to_string_pretty(&report)?)?;
    }
    Ok(())
}
