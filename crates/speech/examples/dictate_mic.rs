//! Live dictation from the default microphone: live text while speaking,
//! final text after a pause, like the assistant pill.
//!
//! ```text
//! cargo run --release -p pilotlight-speech --example dictate_mic -- [OPTIONS]
//!   --seconds N                 stop after N seconds at the latest (default 15)
//!   --engine parakeet|whisper   (whisper needs the `whisper` feature)
//!   --threads N                 engine threads (Parakeet 4, Whisper 8)
//!   --ptt                       push-to-talk: record until Enter, then transcribe everything
//!   --save aufnahme.wav         keep the recording (16 kHz mono) to compare engines later
//!                               with the dictate_file example
//!   --comms                     use the default communications device (headset)
//!   --processing raw|default|speech
//!                               Windows effects on the microphone (default: default);
//!                               speech = Voice Clarity on Copilot+ PCs, opens ~0.25 s slower
//! ```

mod common;

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Args, PeakSampler, engine_choice, fmt_mem, level_bar, ort_runtime, stamp};
use pilotlight_speech::diag::memory_usage;
use pilotlight_speech::paths::dev;
use pilotlight_speech::wav::save_16k_mono;
use pilotlight_speech::{
    AudioInput, CaptureConfig, DeviceRole, Dictation, DictationConfig, DictationEvent,
    MicProcessing, Mode,
};

fn main() {
    if let Err(e) = run() {
        eprintln!("Fehler: {e}");
        std::process::exit(1);
    }
}

/// Rewrites the current console line (live text). Only the tail fits, and
/// padding instead of a VT escape also works in the legacy console.
fn live(line: &str) {
    const WIDTH: usize = 100;
    let chars: Vec<char> = line.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(WIDTH)..].iter().collect();
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\r{tail:<WIDTH$}\r{tail}");
    let _ = out.flush();
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let seconds = args.num("seconds", 15);
    let ptt = args.flag("ptt");

    let engine = engine_choice(&args)?;
    let mut cfg = DictationConfig::new(engine, dev::model_paths().silero_vad(), ort_runtime());
    cfg.input = AudioInput::Microphone(CaptureConfig {
        role: if args.flag("comms") {
            DeviceRole::Communications
        } else {
            DeviceRole::Default
        },
        processing: match args.get("processing").unwrap_or("default") {
            "raw" => MicProcessing::Raw,
            "speech" => MicProcessing::Speech,
            _ => MicProcessing::Default,
        },
        ..CaptureConfig::default()
    });
    if ptt {
        cfg.settings.mode = Mode::PushToTalk;
    }
    let recording = Arc::new(Mutex::new(Vec::<f32>::new()));
    let save: Option<PathBuf> = args.get("save").map(PathBuf::from);
    if save.is_some() {
        let rec = recording.clone();
        cfg.audio_tap = Some(Box::new(move |chunk: &[f32]| {
            rec.lock().unwrap().extend_from_slice(chunk)
        }));
    }

    let sampler = PeakSampler::start();
    let start = Instant::now();
    let (dictation, events) = Dictation::start(cfg)?;
    let dictation = Arc::new(dictation);
    if ptt {
        println!("Push-to-Talk: sprich und drücke dann Enter (spätestens nach {seconds} s).");
        let d = dictation.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            d.stop();
        });
    } else {
        println!(
            "Sprich jetzt. Nach einer Pause von 1,2 s ist das Diktat fertig (spätestens nach {seconds} s)."
        );
    }

    let deadline = start + Duration::from_secs(seconds);
    let mut partial = String::new();
    let mut level = 0.0f32;
    let mut stopped = false;
    let mut mem_loaded = None;
    loop {
        if !stopped && Instant::now() >= deadline {
            stopped = true;
            live("");
            println!("{} Zeit abgelaufen, werte aus …", stamp(start));
            dictation.stop();
        }
        let ev = match events.recv_timeout(Duration::from_millis(50)) {
            Ok(ev) => ev,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        match ev {
            DictationEvent::Listening { device } => println!("{} Mikrofon: {device}", stamp(start)),
            DictationEvent::EngineReady { engine, load_ms } => {
                mem_loaded = Some(memory_usage());
                live("");
                println!("{} {engine} geladen ({load_ms} ms)", stamp(start));
            }
            DictationEvent::Level(l) => {
                level = l.level;
                live(&format!("{} {partial}", level_bar(level)));
            }
            DictationEvent::SpeechStarted => {}
            DictationEvent::Partial { transcript, .. } => {
                partial = transcript;
                live(&format!("{} {partial}", level_bar(level)));
            }
            DictationEvent::Final {
                text,
                timing,
                transcript,
            } => {
                partial = transcript;
                live("");
                println!(
                    "{} Final ({} ms Rechnen{}): {text}",
                    stamp(start),
                    timing.decode_ms,
                    timing
                        .latency_ms
                        .map_or(String::new(), |l| format!(", {l} ms nach Sprechende")),
                );
            }
            DictationEvent::ReadyToSend(text) => {
                live("");
                println!("{} ➜ An die KI ginge: {text}", stamp(start));
            }
            DictationEvent::NoSpeech => {
                live("");
                println!("{} Nichts verstanden.", stamp(start));
            }
            DictationEvent::Warning(w) => {
                live("");
                println!("{} Hinweis: {w}", stamp(start));
            }
            DictationEvent::Error(e) => {
                live("");
                println!("{} Fehler: {e}", stamp(start));
            }
            DictationEvent::Ended => break,
        }
    }
    let mem_end = memory_usage();
    let (peak_ws, peak_private) = sampler.finish();
    if let Some(m) = mem_loaded {
        println!("RAM mit Modell:  {}", fmt_mem(m));
    }
    println!("RAM Spitze:      Working Set {peak_ws:>6} MB, privat {peak_private:>6} MB");
    println!("RAM danach:      {}", fmt_mem(mem_end));

    if let Some(path) = save {
        let pcm = recording.lock().unwrap();
        save_16k_mono(&path, &pcm)?;
        println!(
            "Aufnahme gespeichert: {} ({:.1} s)",
            path.display(),
            pcm.len() as f64 / 16_000.0
        );
    }
    Ok(())
}
