//! The spike's commands.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;
use std::time::Instant;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;

use crate::clip::{self, Text, Vision};
use crate::data::{self, Data, Labels};
use crate::florence::{self, Florence, Task};
use crate::metrics::{self, Ret};
use crate::onnx::{self, dot};
use crate::sampler::Sampler;
use crate::sys::{self, LoadProbe};
use crate::textemb::{self, Gemma};
use crate::wic::{self, Fit, Interp, Wic};
use crate::{Args, write_json};

/// Short queries for latency, as a user would type them.
const QUERIES: &[&str] = &[
    "Hund am Strand", "Sonnenuntergang", "Katze auf dem Sofa", "Geburtstagskuchen", "Berge im Schnee", "rotes Auto",
    "Kinder spielen im Park", "Essen im Restaurant", "Brücke über einen Fluss", "Blumen im Garten", "Flugzeug",
    "Strand mit Palmen", "Frühstück", "alte Kirche", "Fahrrad", "Hochzeit", "Wald im Nebel", "Schiff im Hafen",
    "dog on the beach", "snowy mountains", "a plate of pasta", "Pferd auf der Weide", "Stadt bei Nacht", "Kaffeetasse",
];

fn mib(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
}

fn emb_path(args: &Args, name: &str, part: &str) -> PathBuf {
    args.out().join("emb").join(format!("{name}.{part}.bin"))
}

/// Image embeddings for all (or `--limit`) images, decoded on a second thread.
pub fn embed(args: &Args) -> Result<()> {
    let spec = model_spec(args)?;
    let threads = args.num("threads", 8)?;
    let interp = Interp::parse(args.str_or("interp", "hqcubic"))?;
    let data = Data::load(&args.testdata())?;
    let n = args.num("limit", data.items.len())?.min(data.items.len());
    let env = onnx::env(&args.ort())?;
    let sampler = Sampler::start();
    let mem0 = sys::mem();
    let mut vis = Vision::load(&env, &args.models(), spec, threads, interp)?;
    let mem_loaded = sys::mem();
    let batch = args.num("batch", 8)?.min(vis.max_batch());
    let paths: Vec<PathBuf> = (0..n).map(|i| data.path(i)).collect();
    let (tx, rx) = sync_channel::<Result<(Vec<f32>, usize, f64)>>(4);
    let probe = LoadProbe::start();
    let cpu0 = sys::cpu_seconds();
    let t0 = Instant::now();
    let decoder = std::thread::spawn(move || {
        let wic = match Wic::new() {
            Ok(w) => w,
            Err(e) => return drop(tx.send(Err(e))),
        };
        for chunk in paths.chunks(batch) {
            let t = Instant::now();
            let mut px = Vec::new();
            let r = chunk.iter().try_for_each(|p| -> Result<()> {
                let img = wic.load(p, spec.fit, interp)?;
                wic::to_chw(&img, spec.mean, spec.std, &mut px);
                Ok(())
            });
            if tx.send(r.map(|_| (px, chunk.len(), t.elapsed().as_secs_f64()))).is_err() {
                return;
            }
        }
    });
    let (mut embs, mut decode_s, mut infer_s) = (Vec::with_capacity(n), 0.0, 0.0);
    for msg in rx {
        let (px, k, d) = msg?;
        decode_s += d;
        let t = Instant::now();
        embs.extend(vis.embed(px, k)?);
        infer_s += t.elapsed().as_secs_f64();
        if embs.len() % 400 < k {
            eprintln!("{}: {}/{n} images, {:.1} s", spec.name, embs.len(), t0.elapsed().as_secs_f64());
        }
    }
    decoder.join().ok();
    let secs = t0.elapsed().as_secs_f64();
    let cpu = sys::cpu_seconds() - cpu0;
    let (peak_p, peak_ws) = sampler.take();
    let name = format!("{}{}", spec.name, if interp == Interp::HighQualityCubic { String::new() } else { format!("-{}", args.str_or("interp", "")) });
    // With --limit the file holds the first n images; `eval --subset n` reads it.
    metrics::save(&emb_path(args, &name, "img"), &embs)?;
    let (vd, td) = spec.disk(&args.models());
    let res = json!({
        "model": spec.name, "interp": format!("{interp:?}"), "threads": threads, "batch": batch, "images": n,
        "dim": embs.first().map_or(0, Vec::len), "secs": secs, "images_per_sec": n as f64 / secs,
        "decode_ms_per_image": decode_s * 1e3 / n as f64, "infer_ms_per_image": infer_s * 1e3 / n as f64,
        "cpu_s_per_image": cpu / n as f64, "load_secs": vis.load_secs,
        "vision_mb": vd as f64 / 1e6, "text_mb": td as f64 / 1e6,
        "private_start": mib(mem0.private), "private_loaded": mib(mem_loaded.private), "ws_loaded": mib(mem_loaded.ws),
        "peak_private": mib(peak_p), "peak_ws": mib(peak_ws), "foreign_load": probe.foreign(),
    });
    println!("{}", serde_json::to_string_pretty(&res)?);
    write_json(&args.out().join("embed").join(format!("{name}.json")), &res)
}

/// A named prompt template for tag names.
type Template = (&'static str, fn(&str) -> String);

fn templates(lang: &str) -> [Template; 2] {
    if lang == "de" {
        [("bare", |t| t.to_string()), ("photo", |t| format!("ein Foto von {t}"))]
    } else {
        [("bare", |t| t.to_string()), ("photo", |t| format!("a photo of {t}"))]
    }
}

fn tag_scores(images: &[Vec<f32>], tags: &[Vec<f32>]) -> Vec<Vec<f32>> {
    images.iter().map(|im| tags.iter().map(|t| dot(im, t)).collect()).collect()
}

fn mean_emb(a: &[Vec<f32>], b: &[Vec<f32>]) -> Vec<Vec<f32>> {
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let mut v: Vec<f32> = x.iter().zip(y).map(|(p, q)| p + q).collect();
            onnx::normalize(&mut v);
            v
        })
        .collect()
}

#[derive(Serialize)]
struct TagRun {
    lang: &'static str,
    template: &'static str,
    raw: metrics::Tagging,
    centred: metrics::Tagging,
}

fn tag_runs(lang: &'static str, template: &'static str, images: &[Vec<f32>], tags: &[Vec<f32>], labels: &Labels, well: &[bool]) -> TagRun {
    let mut s = tag_scores(images, tags);
    let raw = metrics::tagging(&s, labels, well);
    metrics::centre_tags(&mut s);
    let centred = metrics::tagging(&s, labels, well);
    println!("  tags {lang} {template:6} raw     {raw}");
    println!("  tags {lang} {template:6} centred {centred}");
    TagRun { lang, template, raw, centred }
}

/// All images, or the first `--subset N` (gallery and queries), with the name suffix.
fn load_data(args: &Args) -> Result<(Data, String)> {
    let mut data = Data::load(&args.testdata())?;
    match args.get("subset") {
        Some(n) => {
            data.items.truncate(n.parse()?);
            Ok((data, format!("-sub{n}")))
        }
        None => Ok((data, String::new())),
    }
}

/// Retrieval with XM3600 captions and zero-shot tagging for a dual encoder.
pub fn eval(args: &Args) -> Result<()> {
    let spec = model_spec(args)?;
    let threads = args.num("threads", 8)?;
    let (data, sub) = load_data(args)?;
    let emb_name = format!("{}{}", spec.name, args.get("interp").map(|i| format!("-{i}")).unwrap_or_default());
    let mut images = metrics::load(&emb_path(args, &emb_name, "img")).context("run `embed` first")?;
    images.truncate(data.items.len());
    anyhow::ensure!(images.len() == data.items.len(), "only {} image vectors: use --subset {}", images.len(), images.len());
    let env = onnx::env(&args.ort())?;
    let mut text = Text::load(&env, &args.models(), spec, threads)?;
    let lower: Option<u8> = args.get("lower").map(str::parse).transpose()?;
    if let Some(l) = lower {
        text.lowercase = l == 1;
    }
    let suffix = match lower {
        Some(l) if (l == 1) != spec.lowercase => format!("-lower{l}"),
        _ => String::new(),
    };
    let txt = args.get("text").map(|t| format!("-{}", t.trim_end_matches(".onnx"))).unwrap_or_default();
    let name = format!("{emb_name}{suffix}{txt}{sub}");
    if !sub.is_empty() {
        metrics::save(&emb_path(args, &name, "img"), &images)?;
    }
    let tags = data::vocab(&Args::spike_dir())?;
    let labels = Labels::load(&args.testdata(), &data, &tags)?;
    let well = Labels::well_labelled(&args.testdata(), &data, 5)?;
    let images8 = metrics::int8_roundtrip(&images);
    let mut ret = HashMap::new();
    let mut query_secs = HashMap::new();
    for lang in ["de", "en"] {
        let q = data.queries(lang);
        let texts: Vec<String> = q.iter().map(|(t, _)| t.clone()).collect();
        let gold: Vec<usize> = q.iter().map(|&(_, g)| g).collect();
        // Variants of one model share the text tower: embed all captions once
        // per (text model, lower-casing) and reuse them, sliced for subsets.
        let cache = emb_path(args, &format!("text-{}-{}-lower{}", spec.dir, spec.text, text.lowercase as u8), &format!("q-{lang}"));
        let qe = match metrics::load(&cache) {
            Ok(mut v) if v.len() >= texts.len() => {
                v.truncate(texts.len());
                v
            }
            _ => {
                let t = Instant::now();
                let qe = text.embed(&texts, 32)?;
                query_secs.insert(lang, t.elapsed().as_secs_f64() / texts.len() as f64);
                if sub.is_empty() {
                    metrics::save(&cache, &qe)?;
                }
                qe
            }
        };
        let r = metrics::retrieval(&qe, &gold, &images);
        let r8 = metrics::retrieval(&qe, &gold, &images8);
        println!("{name} {lang}: {r}\n{name} {lang} int8: {r8}");
        if suffix.is_empty() {
            metrics::save(&emb_path(args, &name, &format!("q-{lang}")), &qe)?;
        }
        ret.insert(lang, (r, r8));
    }
    let mut runs = Vec::new();
    let mut thresholds = HashMap::new();
    for lang in ["de", "en"] {
        let names: Vec<&str> = tags.iter().map(|t| if lang == "de" { t.de.as_str() } else { t.en.as_str() }).collect();
        let mut per = Vec::new();
        for (tname, f) in templates(lang) {
            let texts: Vec<String> = names.iter().map(|n| f(n)).collect();
            let te = text.embed(&texts, 32)?;
            runs.push(tag_runs(lang, tname, &images, &te, &labels, &well));
            per.push(te);
        }
        let ens = mean_emb(&per[0], &per[1]);
        runs.push(tag_runs(lang, "ensemble", &images, &ens, &labels, &well));
        let s = tag_scores(&images, &ens);
        let lo = s.iter().flatten().fold(f32::MAX, |a, &b| a.min(b));
        let hi = s.iter().flatten().fold(f32::MIN, |a, &b| a.max(b));
        let cuts: Vec<f32> = (0..=12).map(|k| lo + (hi - lo) * (0.30 + 0.05 * k as f32)).collect();
        let th = metrics::thresholds(&s, &labels, &well, &cuts);
        for t in &th {
            println!("  thr {lang} cos {:.3}: {:.1} tags/img, precision {:.3}, recall {:.3}", t.cos, t.tags_per_image, t.precision_verified, t.recall);
        }
        thresholds.insert(lang, th);
    }
    let res = json!({
        "model": spec.name, "name": name, "lowercase": text.lowercase,
        "retrieval": ret.iter().map(|(k, (r, r8))| (k.to_string(), json!({"f32": r, "int8": r8}))).collect::<HashMap<_, _>>(),
        "query_secs_batch32": query_secs, "tagging": runs, "tags": tags.len(), "thresholds_ensemble": thresholds,
    });
    write_json(&args.out().join("eval").join(format!("{name}.json")), &res)
}

#[derive(Serialize)]
struct CaptionLine {
    id: String,
    caption: String,
    timing: florence::Timing,
    decode_ms: f64,
}

/// Florence-2 captions for all (or `--limit`) images, one file per task
/// (`--task caption,detailed,more`); the vision encoder runs once per image.
/// Resumes an unfinished run.
pub fn caption(args: &Args) -> Result<()> {
    let task_names: Vec<String> = args.str_or("task", "detailed").split(',').map(String::from).collect();
    let tasks: Vec<Task> = task_names.iter().map(|t| Task::parse(t)).collect::<Result<_>>()?;
    let threads = args.num("threads", 8)?;
    let vision = args.str_or("vision", "vision_encoder_quantized.onnx").to_string();
    let decoder = args.str_or("decoder", "decoder_model_merged_quantized.onnx").to_string();
    let max_new = args.num("max", 128)?;
    let prefix = args.str_or("name", "").to_string();
    let names: Vec<String> = task_names.iter().map(|t| format!("{prefix}{t}")).collect();
    let data = Data::load(&args.testdata())?;
    let n = args.num("limit", data.items.len())?.min(data.items.len());
    let dir = args.out().join("captions");
    std::fs::create_dir_all(&dir)?;
    let done: std::collections::HashSet<String> = std::fs::read_to_string(dir.join(format!("{}.jsonl", names[0])))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v["id"].as_str().map(String::from))
        .collect();
    let todo: Vec<usize> = (0..n).filter(|&i| !done.contains(&data.items[i].id)).collect();
    eprintln!("{} of {n} images to caption ({names:?})", todo.len());
    let env = onnx::env(&args.ort())?;
    let sampler = Sampler::start();
    let mut fl = Florence::load(&env, &args.models().join("florence2-base-ft"), &vision, &decoder, threads)?;
    let mem_loaded = sys::mem();
    let jobs: Vec<(usize, PathBuf)> = todo.iter().map(|&i| (i, data.path(i))).collect();
    let (tx, rx) = sync_channel::<Result<(usize, Vec<f32>, f64)>>(2);
    std::thread::spawn(move || {
        let wic = match Wic::new() {
            Ok(w) => w,
            Err(e) => return drop(tx.send(Err(e))),
        };
        for (i, p) in jobs {
            let t = Instant::now();
            let mut px = Vec::new();
            let r = Florence::prepare(&wic, &p, Interp::HighQualityCubic, &mut px);
            if tx.send(r.map(|_| (i, px, t.elapsed().as_secs_f64() * 1e3))).is_err() {
                return;
            }
        }
    });
    let mut files = names
        .iter()
        .map(|nm| std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{nm}.jsonl"))))
        .collect::<std::io::Result<Vec<_>>>()?;
    let probe = LoadProbe::start();
    let cpu0 = sys::cpu_seconds();
    let t0 = Instant::now();
    let mut sums = vec![florence::Timing::default(); tasks.len()];
    let mut vision_s = 0.0;
    let mut k = 0usize;
    for msg in rx {
        let (i, px, decode_ms) = msg?;
        let tv = Instant::now();
        let feats = fl.image_features(px)?;
        let v = tv.elapsed().as_secs_f64();
        vision_s += v;
        for (j, &task) in tasks.iter().enumerate() {
            let (caption, mut timing) = fl.generate(&feats, task, max_new)?;
            timing.vision = v;
            use std::io::Write;
            writeln!(files[j], "{}", serde_json::to_string(&CaptionLine { id: data.items[i].id.clone(), caption, timing, decode_ms })?)?;
            sums[j].encoder += timing.encoder;
            sums[j].decoder += timing.decoder;
            sums[j].tokens += timing.tokens;
        }
        k += 1;
        if k.is_multiple_of(50) {
            eprintln!("captions: {k}/{} in {:.0} s", todo.len(), t0.elapsed().as_secs_f64());
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    let (peak_p, peak_ws) = sampler.take();
    let k1 = k.max(1) as f64;
    let per_task: Vec<_> = tasks
        .iter()
        .zip(&sums)
        .map(|(t, s)| {
            json!({"task": format!("{t:?}"), "encoder_s": s.encoder / k1, "decoder_s": s.decoder / k1,
                   "tokens_per_image": s.tokens as f64 / k1, "ms_per_token": s.decoder * 1e3 / s.tokens.max(1) as f64})
        })
        .collect();
    let res = json!({
        "tasks": per_task, "threads": threads, "vision": vision, "decoder": decoder, "images": k,
        "secs_per_image_all_tasks": secs / k1, "cpu_s_per_image_all_tasks": (sys::cpu_seconds() - cpu0) / k1,
        "vision_s": vision_s / k1, "load_secs": fl.load_secs,
        "private_loaded": mib(mem_loaded.private), "ws_loaded": mib(mem_loaded.ws),
        "peak_private": mib(peak_p), "peak_ws": mib(peak_ws), "foreign_load": probe.foreign(),
    });
    println!("{}", serde_json::to_string_pretty(&res)?);
    write_json(&dir.join(format!("{prefix}run-t{threads}-{}.json", if k == todo.len() && todo.len() == n { "all" } else { "part" })), &res)
}

fn read_captions(path: &Path) -> Result<HashMap<String, String>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    let mut m = HashMap::new();
    for l in text.lines().filter(|l| !l.is_empty()) {
        let v: serde_json::Value = serde_json::from_str(l)?;
        m.insert(v["id"].as_str().unwrap_or_default().to_string(), v["caption"].as_str().unwrap_or_default().to_string());
    }
    Ok(m)
}

/// Captions embedded with EmbeddingGemma: retrieval and tagging through text.
pub fn eval_captions(args: &Args) -> Result<()> {
    let cap = args.str_or("name", "detailed").to_string();
    let threads = args.num("threads", 8)?;
    let (data, sub) = load_data(args)?;
    let caps = read_captions(&args.out().join("captions").join(format!("{cap}.jsonl")))?;
    let missing = data.items.iter().filter(|it| !caps.contains_key(&it.id)).count();
    anyhow::ensure!(missing == 0, "{missing} images without caption");
    let env = onnx::env(&args.ort())?;
    let mut g = Gemma::load(&env, &args.models(), threads)?;
    let name = format!("cap-{cap}{sub}");
    let docs: Vec<String> = data.items.iter().map(|it| textemb::doc(&caps[&it.id])).collect();
    let t = Instant::now();
    let images = g.embed(&docs, 16)?;
    let doc_secs = t.elapsed().as_secs_f64() / docs.len() as f64;
    metrics::save(&emb_path(args, &name, "img"), &images)?;
    let images8 = metrics::int8_roundtrip(&images);
    let mut ret = HashMap::new();
    for lang in ["de", "en"] {
        let q = data.queries(lang);
        let texts: Vec<String> = q.iter().map(|(t, _)| format!("{}{t}", textemb::QUERY)).collect();
        let gold: Vec<usize> = q.iter().map(|&(_, g)| g).collect();
        let qe = g.embed(&texts, 32)?;
        let r = metrics::retrieval(&qe, &gold, &images);
        let r8 = metrics::retrieval(&qe, &gold, &images8);
        println!("{name} {lang}: {r}\n{name} {lang} int8: {r8}");
        metrics::save(&emb_path(args, &name, &format!("q-{lang}")), &qe)?;
        ret.insert(lang, json!({"f32": r, "int8": r8}));
    }
    let tags = data::vocab(&Args::spike_dir())?;
    let labels = Labels::load(&args.testdata(), &data, &tags)?;
    let well = Labels::well_labelled(&args.testdata(), &data, 5)?;
    let mut runs = Vec::new();
    for lang in ["de", "en"] {
        let texts: Vec<String> =
            tags.iter().map(|t| format!("{}{}", textemb::QUERY, if lang == "de" { &t.de } else { &t.en })).collect();
        let te = g.embed(&texts, 32)?;
        runs.push(tag_runs(lang, "query", &images, &te, &labels, &well));
    }
    let words: f64 = docs.iter().map(|d| d.split_whitespace().count() as f64 - 4.0).sum::<f64>() / docs.len() as f64;
    let res = json!({"name": name, "retrieval": ret, "tagging": runs, "doc_embed_secs_t8_batch16": doc_secs, "avg_caption_words": words, "gemma_load_secs": g.load_secs});
    write_json(&args.out().join("eval").join(format!("{name}.json")), &res)
}

fn zscore(v: &mut [f32]) {
    let n = v.len() as f32;
    let m = v.iter().sum::<f32>() / n;
    let s = (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / n).sqrt().max(1e-6);
    v.iter_mut().for_each(|x| *x = (*x - m) / s);
}

/// Late fusion of two systems: per query, z-scored similarities, weighted sum.
pub fn fuse(args: &Args) -> Result<()> {
    let (a, b) = (args.get("a").context("--a")?, args.get("b").context("--b")?);
    let (data, _) = load_data(args)?;
    let (ia, ib) = (metrics::load(&emb_path(args, a, "img"))?, metrics::load(&emb_path(args, b, "img"))?);
    anyhow::ensure!(ia.len() == data.items.len() && ib.len() == data.items.len(), "gallery sizes differ (use --subset)");
    let mut out = Vec::new();
    for lang in ["de", "en"] {
        let gold: Vec<usize> = data.queries(lang).iter().map(|&(_, g)| g).collect();
        let qa = metrics::load(&emb_path(args, a, &format!("q-{lang}")))?;
        let qb = metrics::load(&emb_path(args, b, &format!("q-{lang}")))?;
        for w in [1.0f32, 0.7, 0.5, 0.3, 0.0] {
            let r: Ret = metrics::retrieval_from_scores(
                |q| {
                    let mut sa: Vec<f32> = ia.iter().map(|im| dot(&qa[q], im)).collect();
                    let mut sb: Vec<f32> = ib.iter().map(|im| dot(&qb[q], im)).collect();
                    zscore(&mut sa);
                    zscore(&mut sb);
                    sa.iter().zip(&sb).map(|(x, y)| w * x + (1.0 - w) * y).collect()
                },
                &gold,
            );
            println!("{lang} w({a})={w:.1}: {r}");
            out.push(json!({"lang": lang, "w": w, "ret": r}));
        }
    }
    write_json(&args.out().join("eval").join(format!("fuse-{a}+{b}.json")), &out)
}

/// End-to-end cost per photo at a given thread count (one process per run).
pub fn bench(args: &Args) -> Result<()> {
    let spec = model_spec(args)?;
    let threads = args.num("threads", 2)?;
    let n: usize = args.num("n", 32)?;
    let data = Data::load(&args.testdata())?;
    let env = onnx::env(&args.ort())?;
    let sampler = Sampler::start();
    let mem0 = sys::mem();
    let mut vis = Vision::load(&env, &args.models(), spec, threads, Interp::HighQualityCubic)?;
    let vis_load_s = vis.load_secs;
    let mem_vis = sys::mem();
    let wic = Wic::new()?;
    let probe = LoadProbe::start();
    let (mut dec, mut inf, mut wall) = (Vec::new(), Vec::new(), Vec::new());
    let mut cpu = 0.0;
    for i in 0..n + 2 {
        // Every 7th image, so the sample spreads over the collection.
        let p = data.path((i * 7) % data.items.len());
        let c0 = sys::cpu_seconds();
        let t0 = Instant::now();
        let mut px = Vec::new();
        vis.prepare(&wic, &p, &mut px)?;
        let t1 = Instant::now();
        vis.embed(px, 1)?;
        let t2 = Instant::now();
        if i >= 2 {
            dec.push((t1 - t0).as_secs_f64() * 1e3);
            inf.push((t2 - t1).as_secs_f64() * 1e3);
            wall.push((t2 - t0).as_secs_f64() * 1e3);
            cpu += sys::cpu_seconds() - c0;
        }
    }
    let foreign = probe.foreign();
    let (peak_idx_p, peak_idx_ws) = sampler.take();
    drop(vis);
    let mem_after_vis = sys::mem();
    let mut text = Text::load(&env, &args.models(), spec, threads)?;
    let mem_text = sys::mem();
    let mut lat = Vec::new();
    for (i, q) in QUERIES.iter().cycle().take(QUERIES.len() + 2).enumerate() {
        let t = Instant::now();
        text.embed(&[q.to_string()], 1)?;
        if i >= 2 {
            lat.push(t.elapsed().as_secs_f64() * 1e3);
        }
    }
    let (peak_q_p, peak_q_ws) = sampler.take();
    let (vd, td) = spec.disk(&args.models());
    let res = json!({
        "model": spec.name, "threads": threads, "images": n, "eco": args.get("eco") == Some("1"),
        "vision_mb": vd as f64 / 1e6, "text_mb": td as f64 / 1e6,
        "vision_load_s": vis_load_s, "text_load_s": text.load_secs,
        "private_start": mib(mem0.private), "private_vision": mib(mem_vis.private), "ws_vision": mib(mem_vis.ws),
        "peak_index_private": mib(peak_idx_p), "peak_index_ws": mib(peak_idx_ws),
        "private_after_unload": mib(mem_after_vis.private),
        "private_text": mib(mem_text.private), "ws_text": mib(mem_text.ws),
        "peak_query_private": mib(peak_q_p), "peak_query_ws": mib(peak_q_ws),
        "decode_ms": median(&mut dec), "infer_ms": median(&mut inf), "wall_ms": median(&mut wall),
        "cpu_s_per_image": cpu / n as f64, "query_ms": median(&mut lat), "foreign_load": foreign,
    });
    println!("{}", serde_json::to_string_pretty(&res)?);
    let eco = if args.get("eco") == Some("1") { "-eco" } else { "" };
    write_json(&args.out().join("bench").join(format!("{}-t{threads}{eco}.json", spec.name)), &res)
}

/// Captioning plus EmbeddingGemma per photo at a given thread count.
pub fn bench_caption(args: &Args) -> Result<()> {
    let threads = args.num("threads", 2)?;
    let n: usize = args.num("n", 12)?;
    let task = Task::parse(args.str_or("task", "detailed"))?;
    let vision = args.str_or("vision", "vision_encoder_quantized.onnx").to_string();
    let decoder = args.str_or("decoder", "decoder_model_merged_quantized.onnx").to_string();
    let data = Data::load(&args.testdata())?;
    let env = onnx::env(&args.ort())?;
    let sampler = Sampler::start();
    let mem0 = sys::mem();
    let mut fl = Florence::load(&env, &args.models().join("florence2-base-ft"), &vision, &decoder, threads)?;
    let mem_fl = sys::mem();
    let wic = Wic::new()?;
    let probe = LoadProbe::start();
    let (mut wall, mut vis, mut enc, mut decs, mut toks, mut decode) = (vec![], vec![], vec![], vec![], vec![], vec![]);
    let mut caps = Vec::new();
    let mut cpu = 0.0;
    for i in 0..n + 1 {
        let p = data.path((i * 7) % data.items.len());
        let c0 = sys::cpu_seconds();
        let t0 = Instant::now();
        let mut px = Vec::new();
        Florence::prepare(&wic, &p, Interp::HighQualityCubic, &mut px)?;
        let d = t0.elapsed().as_secs_f64() * 1e3;
        let (c, tm) = fl.caption(px, task, 128)?;
        if i >= 1 {
            wall.push(t0.elapsed().as_secs_f64());
            decode.push(d);
            vis.push(tm.vision);
            enc.push(tm.encoder);
            decs.push(tm.decoder);
            toks.push(tm.tokens as f64);
            cpu += sys::cpu_seconds() - c0;
            caps.push(c);
        }
    }
    let foreign = probe.foreign();
    let (peak_p, peak_ws) = sampler.take();
    drop(fl);
    let mut g = Gemma::load(&env, &args.models(), threads)?;
    let mem_g = sys::mem();
    let mut gl = Vec::new();
    let c0 = sys::cpu_seconds();
    for c in &caps {
        let t = Instant::now();
        g.embed(&[textemb::doc(c)], 1)?;
        gl.push(t.elapsed().as_secs_f64() * 1e3);
    }
    let gcpu = (sys::cpu_seconds() - c0) / caps.len() as f64;
    let (peak_gp, peak_gws) = sampler.take();
    let res = json!({
        "task": format!("{task:?}"), "threads": threads, "images": n, "vision": vision, "decoder": decoder,
        "private_start": mib(mem0.private), "private_loaded": mib(mem_fl.private), "ws_loaded": mib(mem_fl.ws),
        "peak_private": mib(peak_p), "peak_ws": mib(peak_ws),
        "decode_ms": median(&mut decode), "vision_s": median(&mut vis), "encoder_s": median(&mut enc),
        "decoder_s": median(&mut decs), "tokens": median(&mut toks), "wall_s": median(&mut wall),
        "cpu_s_per_image": cpu / n as f64, "foreign_load": foreign,
        "gemma_private_loaded": mib(mem_g.private), "gemma_peak_private": mib(peak_gp), "gemma_peak_ws": mib(peak_gws),
        "gemma_ms_per_caption": median(&mut gl), "gemma_cpu_s_per_caption": gcpu,
        "captions": caps,
    });
    println!("{}", serde_json::to_string_pretty(&res)?);
    let eco = if args.get("eco") == Some("1") { "-eco" } else { "" };
    write_json(&args.out().join("bench").join(format!("florence-{}-t{threads}{eco}.json", args.str_or("task", "detailed"))), &res)
}

/// Installed WIC codecs, decode cost of large photos, EXIF orientation, HEIC.
pub fn wic_cmd(args: &Args) -> Result<()> {
    let wic = Wic::new()?;
    let dec = wic.codecs(false)?;
    let enc = wic.codecs(true)?;
    println!("decoders:");
    for (n, e) in &dec {
        println!("  {n:45} {e}");
    }
    println!("encoders:");
    for (n, e) in &enc {
        println!("  {n:45} {e}");
    }
    let dir = args.testdata().join("large");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|r| r.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.sort();
    // HEIC from the first large JPEG, if this machine has an encoder for it.
    if let Some(src) = files.iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("large"))) {
        let heic = dir.join("converted.heic");
        if !heic.exists() {
            match wic.encode(src, &heic, &windows::Win32::Graphics::Imaging::GUID_ContainerFormatHeif) {
                Ok(()) => println!("HEIC written: {}", heic.display()),
                Err(e) => println!("HEIC encode failed: {e}"),
            }
            if heic.exists() {
                files.push(heic);
            }
        }
    }
    let mut rows = Vec::new();
    for f in &files {
        let size = wic.size(f);
        let orient = wic.orientation(f);
        let t = |what: &str, fit: Option<(Fit, Interp)>| -> Result<f64> {
            let mut v = Vec::new();
            for _ in 0..5 {
                let t0 = Instant::now();
                match fit {
                    None => drop(wic.decode_full(f)?),
                    Some((fit, i)) => drop(wic.load(f, fit, i)?),
                }
                v.push(t0.elapsed().as_secs_f64() * 1e3);
            }
            let m = median(&mut v);
            println!("  {:30} {what:28} {m:8.1} ms", f.file_name().unwrap().to_string_lossy());
            Ok(m)
        };
        let r = (|| -> Result<serde_json::Value> {
            Ok(json!({
                "file": f.file_name().unwrap().to_string_lossy(), "bytes": std::fs::metadata(f)?.len(),
                "size": size.as_ref().ok(), "orientation": orient,
                "full_decode_ms": t("full decode", None)?,
                "to_224_hqcubic_ms": t("-> 224 squash hqcubic", Some((Fit::Squash(224, 224), Interp::HighQualityCubic)))?,
                "to_224_fant_ms": t("-> 224 squash fant", Some((Fit::Squash(224, 224), Interp::Fant)))?,
                "to_224_twostage_ms": t("-> 224 squash two-stage", Some((Fit::Squash(224, 224), Interp::TwoStage)))?,
                "to_768_twostage_ms": t("-> 768 squash two-stage", Some((Fit::Squash(768, 768), Interp::TwoStage)))?,
                "to_224_crop_ms": t("-> 224 crop hqcubic", Some((Fit::CropShort(224), Interp::HighQualityCubic)))?,
                "to_768_ms": t("-> 768 squash hqcubic", Some((Fit::Squash(768, 768), Interp::HighQualityCubic)))?,
            }))
        })();
        match r {
            Ok(v) => rows.push(v),
            Err(e) => println!("  {}: {e}", f.display()),
        }
    }
    write_json(
        &args.out().join("wic.json"),
        &json!({"decoders": dec, "encoders": enc, "files": rows}),
    )
}

/// Top hits for example queries, shown by their XM3600 German caption.
pub fn demo(args: &Args) -> Result<()> {
    let spec = model_spec(args)?;
    let k = args.num("k", 5)?;
    let data = Data::load(&args.testdata())?;
    let images = metrics::load(&emb_path(args, spec.name, "img"))?;
    let env = onnx::env(&args.ort())?;
    let mut text = Text::load(&env, &args.models(), spec, 4)?;
    let default = "Hund am Strand;Sonnenuntergang am Meer;Kinder spielen;Essen auf einem Teller;Berge mit Schnee;altes Auto;Kirche;Fahrrad;Katze;Hochzeit";
    let queries: Vec<String> = args.str_or("q", default).split(';').map(String::from).collect();
    let qe = text.embed(&queries, 16)?;
    let mut out = String::new();
    for (q, e) in queries.iter().zip(&qe) {
        let mut s: Vec<(f32, usize)> = images.iter().enumerate().map(|(i, im)| (dot(e, im), i)).collect();
        s.sort_by(|a, b| b.0.total_cmp(&a.0));
        out.push_str(&format!("## {q}\n"));
        for &(score, i) in s.iter().take(k) {
            let cap = data.items[i].de.first().cloned().unwrap_or_default();
            out.push_str(&format!("  {score:.3}  {}  {cap}\n", data.items[i].id));
        }
    }
    print!("{out}");
    let path = args.out().join("demo").join(format!("{}.txt", spec.name));
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(path, out)?;
    Ok(())
}

/// Model inputs/outputs and a tokenisation example.
pub fn info(args: &Args) -> Result<()> {
    let spec = model_spec(args)?;
    let env = onnx::env(&args.ort())?;
    let vis = Vision::load(&env, &args.models(), spec, 2, Interp::HighQualityCubic)?;
    println!("{} ({}): vision {} ({:.2} s)\n{}", spec.name, spec.license, spec.vision, vis.load_secs, vis.describe());
    let text = Text::load(&env, &args.models(), spec, 2)?;
    println!("text {} ({:.2} s)\n{}", spec.text, text.load_secs, text.describe());
    for s in ["Ein Hund am Strand.", "ein foto von einem hund", &"Sehr lange Beschreibung ".repeat(30)] {
        let ids = text.ids(s)?;
        println!("{} tokens, last {:?}: {:?}", ids.len(), ids.last(), &ids[..ids.len().min(12)]);
    }
    Ok(())
}

/// Embeddings of the first `--n` images for the Python reference check.
pub fn parity(args: &Args) -> Result<()> {
    let spec = model_spec(args)?;
    let interp = Interp::parse(args.str_or("interp", "hqcubic"))?;
    let n = args.num("n", 16)?;
    let data = Data::load(&args.testdata())?;
    let env = onnx::env(&args.ort())?;
    let mut vis = Vision::load(&env, &args.models(), spec, 8, interp)?;
    let wic = Wic::new()?;
    let mut embs = Vec::new();
    for i in 0..n {
        let mut px = Vec::new();
        vis.prepare(&wic, &data.path(i), &mut px)?;
        embs.extend(vis.embed(px, 1)?);
    }
    let path = args.out().join("parity").join(format!("{}-{}.bin", spec.name, args.str_or("interp", "hqcubic")));
    metrics::save(&path, &embs)?;
    let ids: Vec<&str> = data.items[..n].iter().map(|it| it.id.as_str()).collect();
    std::fs::write(path.with_extension("ids"), ids.join("\n"))?;
    eprintln!("wrote {}", path.display());
    Ok(())
}

/// The `--model` spec, with `--text FILE` replacing its text tower (to compare
/// quantisations of the query side against the same image embeddings).
fn model_spec(args: &Args) -> Result<&'static clip::Spec> {
    let spec = clip::spec(args.str_or("model", "siglip2-b16-224"))?;
    Ok(match args.get("text") {
        None => spec,
        Some(t) => Box::leak(Box::new(clip::Spec { text: Box::leak(t.to_string().into_boxed_str()), ..spec.clone() })),
    })
}
