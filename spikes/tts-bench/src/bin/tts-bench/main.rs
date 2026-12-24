//! tts-bench: synthesise the test sets with one engine, transcribe them with
//! Parakeet, simulate streaming playback. See RESULTS.md for the commands.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use tts_bench::audio;
use tts_bench::engine::Engine;
use tts_bench::normalize::{Lang, for_speech};
use tts_bench::parakeet::Parakeet;
use tts_bench::segment::{Segmenter, raw_sentences, segments};
use tts_bench::sys::{self, Mem};
use tts_bench::wer;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

#[derive(Serialize, Deserialize, Clone)]
struct Item {
    set: String,
    id: String,
    /// What the engine was given (after our normalisation, if any).
    text: String,
    /// What a listener should hear (WER reference).
    reference: String,
    lang: Lang,
    wav: String,
    audio_s: f64,
    synth_ms: f64,
    g2p_ms: f64,
    segments: usize,
    #[serde(default)]
    phonemes: String,
}

#[derive(Serialize, Deserialize)]
struct Run {
    engine: String,
    label: String,
    lang: Lang,
    threads: usize,
    load_ms: f64,
    mem_start: Mem,
    mem_loaded: Mem,
    mem_end: Mem,
    first_audio: serde_json::Value,
    items: Vec<Item>,
    #[serde(default)]
    unknown_phonemes: BTreeMap<String, usize>,
    #[serde(default)]
    oov: Vec<String>,
}

fn read_lines(name: &str) -> Result<Vec<String>> {
    let p = tts_bench::texts_dir().join(name);
    Ok(std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).map(String::from).collect())
}

/// One synthesis job: what the engine reads (segments) and what a listener
/// should hear. Shared by the Rust runs and the Python harness (`texts`).
#[derive(Serialize)]
struct Job {
    set: String,
    id: String,
    segments: Vec<String>,
    reference: String,
    lang: Lang,
    /// Samples go to the sample folder, everything else to the run folder.
    sample: bool,
    pause_ms: u32,
}

fn jobs(lang: Lang, sets: &str) -> Result<Vec<Job>> {
    let mut v = Vec::new();
    if sets.contains("wer") {
        let file = match lang {
            Lang::De => "de_wer.txt",
            Lang::En => "en_wer.txt",
        };
        for (k, s) in read_lines(file)?.iter().enumerate() {
            v.push(Job { set: "wer".into(), id: format!("wer_{:02}", k + 1), segments: vec![s.clone()], reference: s.clone(), lang, sample: false, pause_ms: 0 });
        }
    }
    if sets.contains("text") {
        let file = match lang {
            Lang::De => "de_text.tsv",
            Lang::En => "en_text.tsv",
        };
        for line in read_lines(file)? {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 3 {
                continue;
            }
            for (kind, segs) in [("raw", raw_sentences(f[1])), ("norm", vec![for_speech(f[1], lang)])] {
                v.push(Job { set: format!("text_{kind}"), id: format!("{}_{kind}", f[0]), segments: segs, reference: f[2].to_string(), lang, sample: false, pause_ms: 200 });
            }
        }
    }
    if sets.contains("samples") {
        let mut files: Vec<PathBuf> = std::fs::read_dir(tts_bench::texts_dir().join("samples"))?.filter_map(|d| d.ok().map(|d| d.path())).collect();
        files.sort();
        let prefix = match lang {
            Lang::De => "de_",
            Lang::En => "en_",
        };
        for p in files {
            let name = p.file_stem().unwrap().to_string_lossy().to_string();
            // German voices also read the English paragraph (an English answer with a German voice set).
            let text_lang = if name.starts_with("de_") { Lang::De } else { Lang::En };
            if !name.starts_with(prefix) && !(lang == Lang::De && name == "en_04_english") {
                continue;
            }
            let md = std::fs::read_to_string(&p)?;
            let reference = segments(&md, text_lang).join(" ");
            v.push(Job { set: "samples".into(), id: name.clone(), segments: segments(&md, text_lang), reference: reference.clone(), lang: text_lang, sample: true, pause_ms: 250 });
            if name.contains("03_") || name.contains("05_") {
                v.push(Job { set: "samples".into(), id: format!("{name}_roh"), segments: raw_sentences(md.trim()), reference, lang: text_lang, sample: true, pause_ms: 250 });
            }
        }
    }
    Ok(v)
}

fn first_texts(lang: Lang) -> (&'static str, &'static str) {
    match lang {
        Lang::De => ("Morgen wird es in München überwiegend sonnig, am Nachmittag können einzelne Schauer aufziehen.", "Morgen wird es in München überwiegend sonnig,"),
        Lang::En => ("Tomorrow will be mostly sunny in London, with a chance of showers in the afternoon.", "Tomorrow will be mostly sunny in London,"),
    }
}

/// Synthesises segments and joins them with a pause, as the pill would play them.
fn synth_segments(e: &mut Engine, segs: &[String], pause_ms: u32) -> Result<(Vec<f32>, u32, f64, f64, String)> {
    let mut out = Vec::new();
    let mut sr = 0;
    let (mut ms, mut g2p) = (0.0, 0.0);
    let mut phon = Vec::new();
    for (k, s) in segs.iter().enumerate() {
        let t = Instant::now();
        let (a, r) = e.synth(s)?;
        ms += t.elapsed().as_secs_f64() * 1e3;
        g2p += e.last_g2p_ms;
        if !e.last_phonemes.is_empty() {
            phon.push(e.last_phonemes.clone());
        }
        sr = r;
        if k > 0 {
            out.extend(audio::silence(sr, pause_ms));
        }
        out.extend(a);
    }
    Ok((out, sr, ms, g2p, phon.join(" | ")))
}

fn cmd_run(args: &[String]) -> Result<()> {
    let spec = arg(args, "--engine").context("--engine")?;
    let threads: usize = arg(args, "--threads").map(|s| s.parse()).transpose()?.unwrap_or(4);
    let label = arg(args, "--label").unwrap_or_else(|| spec.replace(':', "_"));
    let sets = arg(args, "--sets").unwrap_or_else(|| "first,wer,text,samples".into());
    let out_dir = tts_bench::data_dir().join("out").join(&label);
    let sample_dir = tts_bench::data_dir().join("samples").join(&label);
    std::fs::create_dir_all(&out_dir)?;

    let mem_start = sys::mem();
    let mut e = Engine::load(&spec, threads)?;
    let mem_loaded = sys::mem();
    let lang = e.lang;
    eprintln!("{spec}: loaded in {:.0} ms, private {:.1} MB", e.load_ms, mem_loaded.private_mb - mem_start.private_mb);
    let mut items = Vec::new();

    // Time to first audio for a typical first sentence: cold (first call after
    // loading) and warm, whole sentence and split at the comma.
    let mut first_audio = json!({});
    if sets.contains("first") {
        let (full, part) = first_texts(lang);
        let mut measure = |text: &str| -> Result<(f64, Vec<f64>, f64)> {
            let t = Instant::now();
            let (a, sr) = e.synth(text)?;
            let cold = t.elapsed().as_secs_f64() * 1e3;
            let mut warm = Vec::new();
            for _ in 0..5 {
                let t = Instant::now();
                e.synth(text)?;
                warm.push(t.elapsed().as_secs_f64() * 1e3);
            }
            warm.sort_by(|a, b| a.partial_cmp(b).unwrap());
            Ok((cold, warm, audio::duration_s(a.len(), sr)))
        };
        let (cold, warm, dur) = measure(full)?;
        let (_, warm_part, dur_part) = measure(part)?;
        eprintln!("first audio: cold {cold:.0} ms, warm {:.0} ms for {dur:.2} s; up to the comma {:.0} ms for {dur_part:.2} s", warm[2], warm_part[2]);
        first_audio = json!({
            "text": full, "chars": full.chars().count(), "audio_s": dur, "cold_ms": cold, "warm_ms": warm,
            "warm_median_ms": warm[2], "part_text": part, "part_audio_s": dur_part, "part_warm_median_ms": warm_part[2],
        });
    }

    if sets.contains("samples") {
        std::fs::create_dir_all(&sample_dir)?;
    }
    for j in jobs(lang, &sets)? {
        let (a, sr, ms, g2p, ph) = synth_segments(&mut e, &j.segments, j.pause_ms)?;
        let file = format!("{}.wav", j.id);
        let wav = if j.sample { sample_dir.join(&file) } else { out_dir.join(&file) };
        audio::write_wav(&wav, &a, sr)?;
        let wav = if j.sample { wav.to_string_lossy().to_string() } else { file };
        items.push(Item { set: j.set, id: j.id, text: j.segments.join(" "), reference: j.reference, lang: j.lang, wav, audio_s: audio::duration_s(a.len(), sr), synth_ms: ms, g2p_ms: g2p, segments: j.segments.len(), phonemes: ph });
    }
    let (a, ms): (f64, f64) = items.iter().filter(|i| i.set == "wer").fold((0.0, 0.0), |(a, m), i| (a + i.audio_s, m + i.synth_ms));
    if a > 0.0 {
        eprintln!("wer set: {a:.1} s audio in {ms:.0} ms, RTF {:.3}", ms / 1e3 / a);
    }

    let mut unknown = BTreeMap::new();
    let mut oov = Vec::new();
    let parts = match &e.kind {
        tts_bench::engine::Kind::Piper { piper, g2p } => Some((&piper.unknown, g2p)),
        tts_bench::engine::Kind::Kitten { kitten, g2p } => Some((&kitten.unknown, g2p)),
        tts_bench::engine::Kind::Win(_) => None,
    };
    if let Some((unk, g2p)) = parts {
        for (k, v) in unk {
            unknown.insert(format!("{k} (U+{:04X})", *k as u32), *v);
        }
        if let tts_bench::engine::G2p::Lexicon(l) = g2p {
            oov = l.oov.clone();
        }
    }
    let run = Run { engine: spec.clone(), label: label.clone(), lang, threads, load_ms: e.load_ms, mem_start, mem_loaded, mem_end: sys::mem(), first_audio, items, unknown_phonemes: unknown, oov };
    std::fs::write(out_dir.join("run.json"), serde_json::to_string_pretty(&run)?)?;
    eprintln!(
        "{label}: private +{:.1} MB loaded, peak private +{:.1} MB, peak WS {:.1} MB",
        run.mem_loaded.private_mb - run.mem_start.private_mb,
        run.mem_end.peak_private_mb - run.mem_start.private_mb,
        run.mem_end.peak_working_set_mb
    );
    Ok(())
}

/// Predicted naturalness (UTMOS) of the WER sentences and the samples in the
/// voice's own language; one clip per sentence or sample.
fn cmd_mos(args: &[String]) -> Result<()> {
    let label = arg(args, "--label").context("--label")?;
    let out_dir = tts_bench::data_dir().join("out").join(&label);
    let run: Run = serde_json::from_str(&std::fs::read_to_string(out_dir.join("run.json"))?)?;
    let mut m = tts_bench::mos::Utmos::load(&tts_bench::models_dir().join("mos").join("utmos22_strong.onnx"), 4)?;
    let mut per_set: BTreeMap<String, Vec<f32>> = BTreeMap::new();
    let mut rows = Vec::new();
    for it in &run.items {
        let own_sample = it.set == "samples" && !it.id.ends_with("_roh") && it.lang == run.lang;
        if it.set != "wer" && !own_sample {
            continue;
        }
        let wav = if Path::new(&it.wav).is_absolute() { PathBuf::from(&it.wav) } else { out_dir.join(&it.wav) };
        let (pcm, sr) = audio::read_wav_file(&wav)?;
        let pcm = audio::resample(&pcm, sr, 16_000);
        let s = m.score(&pcm)?;
        per_set.entry(it.set.clone()).or_default().push(s);
        rows.push(json!({"id": it.id, "set": it.set, "mos": s}));
    }
    let totals: BTreeMap<String, f32> = per_set.iter().map(|(k, v)| (k.clone(), v.iter().sum::<f32>() / v.len() as f32)).collect();
    for (k, v) in &totals {
        eprintln!("{label} {k}: UTMOS {v:.2}");
    }
    std::fs::write(out_dir.join("mos.json"), serde_json::to_string_pretty(&json!({"totals": totals, "items": rows}))?)?;
    Ok(())
}

fn cmd_asr(args: &[String]) -> Result<()> {
    let label = arg(args, "--label").context("--label")?;
    let out_dir = tts_bench::data_dir().join("out").join(&label);
    let run: Run = serde_json::from_str(&std::fs::read_to_string(out_dir.join("run.json"))?)?;
    let mut asr = Parakeet::load(&tts_bench::models_dir().join("stt").join("parakeet-tdt-0.6b-v3-int8"), 4)?;
    let mut per_set: BTreeMap<String, wer::ErrorCounts> = BTreeMap::new();
    let mut rows = Vec::new();
    for it in &run.items {
        let wav = if Path::new(&it.wav).is_absolute() { PathBuf::from(&it.wav) } else { out_dir.join(&it.wav) };
        let (pcm, sr) = audio::read_wav_file(&wav)?;
        let pcm = audio::resample(&pcm, sr, 16_000);
        let hyp = asr.text(&pcm)?;
        let e = wer::score(&it.reference, &hyp, it.lang);
        per_set.entry(it.set.clone()).or_default().add(e);
        rows.push(json!({"id": it.id, "set": it.set, "reference": it.reference, "hyp": hyp, "wer": e.wer(), "word_edits": e.word_edits, "ref_words": e.ref_words}));
    }
    let totals: BTreeMap<String, serde_json::Value> =
        per_set.iter().map(|(k, v)| (k.clone(), json!({"wer": v.wer(), "cer": v.cer(), "word_edits": v.word_edits, "ref_words": v.ref_words}))).collect();
    for (k, v) in &per_set {
        eprintln!("{label} {k}: WER {:.1} % ({}/{}), CER {:.1} %", v.wer() * 100.0, v.word_edits, v.ref_words, v.cer() * 100.0);
    }
    std::fs::write(out_dir.join("asr.json"), serde_json::to_string_pretty(&json!({"totals": totals, "items": rows}))?)?;
    Ok(())
}

/// Streaming simulation: the answer arrives at `--cps` characters per second,
/// segments go to the engine as soon as they are complete, audio plays in
/// order. Synthesis times are real; arrival and playback run on a virtual clock.
fn cmd_stream(args: &[String]) -> Result<()> {
    let spec = arg(args, "--engine").context("--engine")?;
    let md_path = arg(args, "--md").context("--md")?;
    let threads: usize = arg(args, "--threads").map(|s| s.parse()).transpose()?.unwrap_or(4);
    let cps: f64 = arg(args, "--cps").map(|s| s.parse()).transpose()?.unwrap_or(200.0);
    let split: Option<usize> = arg(args, "--first-split").map(|s| s.parse()).transpose()?;
    let md = std::fs::read_to_string(&md_path)?;
    let mut e = Engine::load(&spec, threads)?;
    let lang = if Path::new(&md_path).file_name().is_some_and(|n| n.to_string_lossy().starts_with("en_")) { Lang::En } else { Lang::De };
    // Warm up once, as the pill would while the LLM request is in flight.
    e.synth(match lang {
        Lang::De => "Hallo.",
        Lang::En => "Hello.",
    })?;
    let mut seg = Segmenter::new(lang);
    seg.first_split_chars = split;
    let chars: Vec<char> = md.chars().collect();
    let chunk = 4; // ~ one token
    let mut emitted: Vec<(f64, String)> = Vec::new();
    for (k, c) in chars.chunks(chunk).enumerate() {
        let t = (k + 1) as f64 * chunk as f64 / cps;
        let s: String = c.iter().collect();
        for x in seg.push(&s) {
            emitted.push((t, x));
        }
    }
    let t_end = chars.len() as f64 / cps;
    for x in seg.finish() {
        emitted.push((t_end, x));
    }
    let pause = 0.25;
    let (mut synth_free, mut play_end) = (0.0f64, 0.0f64);
    let mut first_audio = None;
    let mut gaps = 0.0;
    let mut timeline = Vec::new();
    for (k, (t_ready, text)) in emitted.iter().enumerate() {
        let t0 = Instant::now();
        let (a, sr) = e.synth(text)?;
        let synth = t0.elapsed().as_secs_f64();
        let start = t_ready.max(synth_free);
        let done = start + synth;
        synth_free = done;
        let dur = audio::duration_s(a.len(), sr);
        let want = if k == 0 { done } else { play_end + pause };
        let play = done.max(want);
        if k > 0 && play > want {
            gaps += play - want;
        }
        if first_audio.is_none() {
            first_audio = Some(play);
        }
        play_end = play + dur;
        timeline.push(json!({"ready_s": t_ready, "synth_ms": synth * 1e3, "play_s": play, "audio_s": dur, "text": text}));
        eprintln!("{t_ready:6.2} s ready  {:6.0} ms synth  plays {play:6.2}-{play_end:6.2} s  {text}", synth * 1e3);
    }
    let first_ready = emitted.first().map(|x| x.0).unwrap_or(0.0);
    let fa = first_audio.unwrap_or(0.0);
    eprintln!(
        "first segment complete after {first_ready:.2} s of streaming, audio at {fa:.2} s (+{:.0} ms); answer complete {t_end:.2} s, speech ends {play_end:.2} s; gaps {gaps:.2} s",
        (fa - first_ready) * 1e3
    );
    let label = arg(args, "--label").unwrap_or_else(|| spec.replace(':', "_"));
    let out_dir = tts_bench::data_dir().join("out").join(&label);
    std::fs::create_dir_all(&out_dir)?;
    let name = format!("stream_{}_{}.json", Path::new(&md_path).file_stem().unwrap().to_string_lossy(), split.map(|s| s.to_string()).unwrap_or("nosplit".into()));
    std::fs::write(
        out_dir.join(name),
        serde_json::to_string_pretty(&json!({"cps": cps, "first_ready_s": first_ready, "first_audio_s": fa, "answer_done_s": t_end, "speech_end_s": play_end, "gaps_s": gaps, "timeline": timeline}))?,
    )?;
    Ok(())
}

fn main() -> Result<()> {
    // WinRT needs the apartment; MTA, the synthesiser is used from this thread only.
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("voices") => {
            for (n, l, id) in tts_bench::winrt::voices()? {
                println!("{n} | {l} | {id}");
            }
        }
        Some("phon") => {
            let text = arg(&args, "--text").context("--text")?;
            let voice = arg(&args, "--voice").unwrap_or("de".into());
            let lang = if voice.starts_with("de") { Lang::De } else { Lang::En };
            let norm = if flag(&args, "--norm") { for_speech(&text, lang) } else { text.clone() };
            let mut es = tts_bench::espeak::Espeak::load(&tts_bench::espeak::default_dir())?;
            println!("text:   {norm}");
            println!("espeak: {}", es.phonemize(&norm, &voice)?);
            if lang == Lang::De {
                let mut lx = tts_bench::lexicon::Lexicon::load(&tts_bench::models_dir().join("lexicon").join("lexicon.txt"))?;
                println!("lexicon: {}", lx.phonemize(&norm));
                println!("oov: {:?}", lx.oov);
            }
        }
        Some("norm") => {
            let text = arg(&args, "--text").context("--text")?;
            let lang = Lang::parse(&arg(&args, "--lang").unwrap_or("de".into())).context("--lang de|en")?;
            for s in segments(&text, lang) {
                println!("{s}");
            }
        }
        Some("run") => cmd_run(&args)?,
        Some("mos") => cmd_mos(&args)?,
        Some("lexphon") => {
            // Lexicon phonemes (espeak conventions) for every segment of a job list,
            // so the Python engines can try the non-GPL G2P as well.
            let jobs: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(arg(&args, "--jobs").context("--jobs")?)?)?;
            let mut lex = tts_bench::lexicon::Lexicon::load(&tts_bench::models_dir().join("lexicon").join("lexicon.txt"))?;
            let mut out = serde_json::Map::new();
            let mut texts: Vec<String> = vec![jobs["first"].as_str().unwrap_or("").into(), jobs["first_part"].as_str().unwrap_or("").into()];
            for j in jobs["jobs"].as_array().context("jobs")? {
                for s in j["segments"].as_array().context("segments")? {
                    texts.push(s.as_str().unwrap_or("").into());
                }
            }
            for t in texts {
                let ph = lex.phonemize(&t);
                out.insert(t, json!(ph));
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Some("texts") => {
            // Jobs for the Python harness, so every engine reads exactly the same text.
            let lang = Lang::parse(&arg(&args, "--lang").unwrap_or("de".into())).context("--lang de|en")?;
            let (full, part) = first_texts(lang);
            let out = json!({"lang": lang, "first": full, "first_part": part, "jobs": jobs(lang, "wer,text,samples")?});
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Some("asr") => cmd_asr(&args)?,
        Some("stream") => cmd_stream(&args)?,
        _ => bail!("usage: tts-bench voices | phon --text T [--voice de] [--norm] | norm --text T --lang de | run --engine SPEC [--threads N] [--label L] [--sets first,wer,text,samples] | asr --label L | stream --engine SPEC --md FILE [--cps 200] [--first-split 80]"),
    }
    Ok(())
}
