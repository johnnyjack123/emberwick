//! Wake-word spike CLI.
//!
//!   wakeword inspect <model.onnx>
//!   wakeword oww-trace --wav <f> [--word hey_jarvis_v0.1.onnx]
//!   wakeword kws-trace --wav <f> --keywords <file> [--threshold 0.25] [--boost 1.0] [--fp32]
//!   wakeword spk-embed --model <f> --wav <f>
//!   wakeword eval --engine oww|kws --pos <stream.wav> --neg <playlist.txt> [engine options] [--vad] [--out <json>]
//!   wakeword cpu --engine oww|kws|vad|none --wav <f> [--vad] [--seconds 120] [--packet-ms 20]
//!   wakeword spk-eval --model <f> --manifest <jsonl> [--out <json>]

mod cpu;
mod detector;
mod eval;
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
pub fn models_dir() -> PathBuf {
    crate_dir().join("models")
}
pub fn vad_model() -> PathBuf {
    if let Ok(p) = std::env::var("SILERO_VAD") {
        return PathBuf::from(p);
    }
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    PathBuf::from(local).join("CircleToSearch/models/stt/silero-vad/silero_vad.onnx")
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
