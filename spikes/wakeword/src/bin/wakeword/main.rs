//! Wake-word spike CLI.
//!
//!   wakeword inspect <model.onnx>
//!   wakeword oww-trace --wav <f> [--word hey_jarvis_v0.1.onnx]
//!   wakeword kws-trace --wav <f> --keywords <file> [--threshold 0.25] [--boost 1.0] [--fp32]
//!   wakeword spk-embed --model <f> --wav <f>
//!   wakeword eval --engine oww|kws --pos <stream.wav> --neg <playlist.txt> [engine options] [--vad] [--out <json>]
//!   wakeword cpu --engine oww|kws|ctc|vad|none --wav <f> [--vad] [--seconds 120] [--packet-ms 20] [--model <dir> --phrase "a;b"]
//!   wakeword spk-eval --model <f> --manifest <jsonl> [--out <json>]
//!   wakeword ctc-trace --model <dir> (--wav <f> [--from s --secs n] | --list <playlist> [--n 10]) [--hop s --left s --right s]
//!   wakeword asr-dump (--model <dir> | --parakeet <dir>) (--pos <stream.wav> | --list <playlist>) --out <base> [--hop --left --right]
//!   wakeword asr-eval --dumps <dir> --phrases "jarvis=Hey Jarvis;..." [--neg mls,noise,fleurs] [--tail 0.12] [--alpha 1] [--ins 0] [--del 0] [--word-min] [--class-w 0.6] [--neigh-w 0.25] [--phonetic] [--out <json>]
//!   wakeword asr-eval-enroll --dumps <dir> --phrases "lumo=Okay Lumo" [--enroll-only] [scoring options as asr-eval]
//!   wakeword asr-debug --dump <base> --phrase <text> [--events 0,5,9]
//!   wakeword qbe-dump (--pos <stream.wav> | --list <playlist>) --out <base>
//!   wakeword qbe-eval --emb <dir> --phrases "lumo=Okay Lumo" [--takes 3] [--center] [--t-from 0.2 --t-to 0.3] [--zipa <dir> --text-th 0.15]

mod asr;
mod cpu;
mod detector;
mod eval;
mod qbe;
mod spkeval;

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use wakeword::audio::load_wav;
use wakeword::kws::{KwsModel, KwsStream};
use wakeword::ortrt::{self, SessionOpts};
use wakeword::oww::{Frontend, WakeWord};
use wakeword::spk::SpeakerModel;

pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
/// `WAKEWORD_MODELS` points a git worktree at the main checkout's models.
pub fn models_dir() -> PathBuf {
    std::env::var("WAKEWORD_MODELS").map(PathBuf::from).unwrap_or_else(|_| crate_dir().join("models"))
}
/// The spike keeps its own copy (`models/vad/`); the app's folder is only a fallback.
pub fn vad_model() -> PathBuf {
    if let Ok(p) = std::env::var("SILERO_VAD") {
        return PathBuf::from(p);
    }
    let own = models_dir().join("vad/silero_vad.onnx");
    if own.is_file() {
        return own;
    }
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    PathBuf::from(local).join("Emberwick/models/stt/silero-vad/silero_vad.onnx")
}

pub struct Args {
    pub cmd: String,
    pub pos: Vec<String>,
    pub kv: HashMap<String, String>,
    pub flags: Vec<String>,
}

impl Args {
    fn parse() -> Self {
        let mut it = std::env::args().skip(1);
        let cmd = it.next().unwrap_or_default();
        let (mut pos, mut kv, mut flags) = (Vec::new(), HashMap::new(), Vec::new());
        let rest: Vec<String> = it.collect();
        let mut i = 0;
        while i < rest.len() {
            if let Some(k) = rest[i].strip_prefix("--") {
                if i + 1 < rest.len() && !rest[i + 1].starts_with("--") {
                    kv.insert(k.to_string(), rest[i + 1].clone());
                    i += 2;
                } else {
                    flags.push(k.to_string());
                    i += 1;
                }
            } else {
                pos.push(rest[i].clone());
                i += 1;
            }
        }
        Self { cmd, pos, kv, flags }
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.kv.get(k).map(String::as_str)
    }
    pub fn req(&self, k: &str) -> Result<&str> {
        self.get(k).with_context(|| format!("--{k} missing"))
    }
    pub fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> T {
        self.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    pub fn flag(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.cmd.as_str() {
        "inspect" => {
            for p in &args.pos {
                let s = ortrt::load_session(&PathBuf::from(p), SessionOpts::default())?;
                println!("{p}\n{}", ortrt::describe(&s));
            }
        }
        "oww-trace" => oww_trace(&args)?,
        "kws-trace" => kws_trace(&args)?,
        "spk-embed" => {
            let mut m = SpeakerModel::load(&PathBuf::from(args.req("model")?), SessionOpts::default())?;
            let wav = load_wav(&PathBuf::from(args.req("wav")?))?;
            let e = m.embed(&wav)?;
            println!("dim {} first {:?}", e.len(), &e[..8]);
            if let Some(other) = args.get("wav2") {
                let e2 = m.embed(&load_wav(&PathBuf::from(other))?)?;
                println!("cosine {:.4}", wakeword::spk::cosine(&e, &e2));
            }
        }
        "ctc-trace" => ctc_trace(&args)?,
        "asr-dump" => asr::dump(&args)?,
        "asr-eval" => asr::eval(&args)?,
        "asr-debug" => asr::debug(&args)?,
        "asr-eval-enroll" => asr::eval_enroll(&args)?,
        "qbe-dump" => qbe::dump(&args)?,
        "qbe-eval" => qbe::eval(&args)?,
        "eval" => eval::run(&args)?,
        "cpu" => cpu::run(&args)?,
        "spk-eval" => spkeval::run(&args)?,
        other => bail!("unknown command {other:?}"),
    }
    Ok(())
}

fn oww_trace(args: &Args) -> Result<()> {
    let dir = models_dir().join("oww");
    let word = args.get("word").unwrap_or("hey_jarvis_v0.1.onnx");
    let mut fe = Frontend::new(&dir, SessionOpts::default())?;
    let mut ww = WakeWord::new(&PathBuf::from(word).is_absolute().then(|| PathBuf::from(word)).unwrap_or(dir.join(word)), SessionOpts::default())?;
    let wav = load_wav(&PathBuf::from(args.req("wav")?))?;
    let mut chunk = 0usize;
    let mut best = (0f32, 0usize);
    fe.push(&wav, |fe| {
        let s = ww.score(fe)?;
        // The reference zeroes the first 5 predictions while buffers fill.
        let s = if chunk < 5 { 0.0 } else { s };
        if s > best.0 {
            best = (s, chunk);
        }
        if s >= 0.01 || args.flag("all") {
            println!("{:7.2} s  {:.4}", (chunk + 1) as f32 * 0.08, s);
        }
        chunk += 1;
        Ok(())
    })?;
    println!("max {:.4} at {:.2} s ({} chunks)", best.0, (best.1 + 1) as f32 * 0.08, chunk);
    Ok(())
}

fn kws_trace(args: &Args) -> Result<()> {
    let dir = args.get("model").map(PathBuf::from).unwrap_or(models_dir().join("kws/gigaspeech"));
    let model = KwsModel::load(&dir, !args.flag("fp32"), SessionOpts::default())?;
    let kw_text = std::fs::read_to_string(args.req("keywords")?)?;
    let kws = model.parse_keywords(&kw_text, args.num("boost", 1.0), args.num("threshold", 0.25))?;
    let mut stream = KwsStream::new(model, &kws)?;
    let mut wav = load_wav(&PathBuf::from(args.req("wav")?))?;
    // Same tail padding as the sherpa-onnx examples, so the last word is decoded.
    wav.extend(std::iter::repeat_n(0.0, 16_000 * 66 / 100));
    for (i, piece) in wav.chunks(1600).enumerate() {
        for d in stream.accept(piece)? {
            println!("{:7.2} s (fed {:.2} s)  {}", d.frame as f32 * 0.01, (i + 1) as f32 * 0.1, d.phrase);
        }
    }
    Ok(())
}

fn ctc_trace(args: &Args) -> Result<()> {
    use wakeword::ctc::{ChunkConfig, ChunkedCtc, CtcModel};
    let t0 = std::time::Instant::now();
    let mut model = CtcModel::load(&PathBuf::from(args.req("model")?), SessionOpts::default())?;
    println!("loaded in {:.0} ms, frame shift {:.3} s, vocab {}", t0.elapsed().as_secs_f64() * 1000.0, model.frame_shift, model.vocab());
    let wavs: Vec<PathBuf> = match args.get("list") {
        Some(l) => eval::read_playlist(std::path::Path::new(l))?.into_iter().take(args.num("n", 10usize)).collect(),
        None => vec![PathBuf::from(args.req("wav")?)],
    };
    let chunked = args.get("hop").is_some();
    let mut cm = None;
    for w in &wavs {
        let mut wav = load_wav(w)?;
        if let Some(from) = args.get("from") {
            let a = ((from.parse::<f64>()? * 16_000.0) as usize).min(wav.len());
            let b = (a + (args.num("secs", 4.0f64) * 16_000.0) as usize).min(wav.len());
            wav = wav[a..b].to_vec();
        }
        let t = std::time::Instant::now();
        let text = if chunked {
            let ch = cm.get_or_insert_with(|| None::<ChunkedCtc>);
            if ch.is_none() {
                let m = CtcModel::load(&PathBuf::from(args.req("model")?), SessionOpts::default())?;
                *ch = Some(ChunkedCtc::new(m, ChunkConfig::from_secs(args.num("hop", 0.4), args.num("left", 0.8), args.num("right", 0.3))));
            }
            let ch = ch.as_mut().unwrap();
            let mut frames = Vec::new();
            // A gap in positions starts a new region, like a reopened VAD gate.
            let base = 10_000_000 * (wavs.iter().position(|x| x == w).unwrap() + 1);
            for (i, piece) in wav.chunks(320).enumerate() {
                ch.push(piece, base + i * 320, &mut frames)?;
            }
            let v = ch.model.vocab();
            let flat: Vec<f32> = frames.iter().flat_map(|f| f.logp.iter().copied()).collect();
            ch.model.greedy(&flat, flat.len() / v)
        } else {
            let (lp, frames, _) = model.logprobs(&wav)?;
            model.greedy(&lp, frames)
        };
        let dt = t.elapsed().as_secs_f64();
        println!("{} ({:.1} s audio, {:.0} ms, rtf {:.3})\n  {}", w.file_name().unwrap().to_string_lossy(), wav.len() as f64 / 16000.0, dt * 1000.0, dt / (wav.len() as f64 / 16000.0), text);
    }
    Ok(())
}
