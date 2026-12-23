//! Runs the dictation controller on recorded speech, paced like a live
//! microphone, and prints partials, finals, timings and RAM.
//!
//! ```text
//! cargo run --release -p emberwick-speech --example dictate_file -- [OPTIONS] [a.wav b.wav ...]
//!   --engine parakeet|whisper   (whisper needs the `whisper` feature)
//!   --threads N                 engine threads (Parakeet 4, Whisper 8)
//!   --fleurs                    add a FLEURS sentence (real speaker) to the default clips
//!   --ptt                       push-to-talk: transcribe the whole recording at its end
//!   --fast                      feed as fast as possible instead of in real time
//!   --pause-ms N                extra quiet between the clips (default 0)
//! ```
//!
//! Without WAV arguments it strings together Hedda sentences from the
//! stt-bench test data. Each clip ends with ~0.8 s of quiet: segments close
//! after 0.6 s, the request is sent after 1.2 s, so this is one dictation in
//! several segments. 1.6 s of quiet at the end let it finish on its own.

mod common;

use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{Args, PeakSampler, engine_choice, fmt_mem, median, ort_runtime, stamp};
use emberwick_speech::diag::memory_usage;
use emberwick_speech::paths::dev;
use emberwick_speech::wav::{comfort_noise, load_16k_mono};
use emberwick_speech::{
    AudioInput, Dictation, DictationConfig, DictationEvent, Mode, SAMPLE_RATE,
};

fn expected_text(wav: &Path) -> Option<String> {
    let manifest =
        emberwick_core::files::read_to_string(wav.parent()?.join("manifest.jsonl")).ok()?;
    let name = wav.file_name()?.to_str()?;
    let line = manifest.lines().find(|l| l.contains(name))?;
    let rest = &line[line.find("\"text\"")? + 6..];
    let rest = &rest[rest.find('"')? + 1..];
    Some(rest[..rest.find('"')?].to_string())
}

fn default_clips(with_fleurs: bool) -> Vec<PathBuf> {
    let data = dev::testdata_dir();
    let mut clips: Vec<PathBuf> = ["hedda_01", "hedda_04", "hedda_02", "hedda_08"]
        .iter()
        .map(|n| data.join("hedda").join(format!("{n}.wav")))
        .collect();
    if with_fleurs {
        // 8.6 s, few pauses: long enough for several partials.
        clips.insert(
            2,
            data.join("fleurs")
                .join("fleurs_1705_10320843719886214788.wav"),
        );
    }
    clips
}

fn main() {
    if let Err(e) = run() {
        eprintln!("Fehler: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    // Files named on the command line are readable while the example runs.
    let _grants = args
        .positional
        .iter()
        .map(emberwick_core::files::grant_read)
        .collect::<Result<Vec<_>, _>>()?;
    let clips: Vec<PathBuf> = if args.positional.is_empty() {
        default_clips(args.flag("fleurs"))
    } else {
        args.positional.iter().map(PathBuf::from).collect()
    };

    let mem_start = memory_usage();
    let mut seed = 7u32;
    let mut audio = comfort_noise(SAMPLE_RATE * 8 / 10, &mut seed);
    println!("Audio:");
    for clip in &clips {
        let pcm = load_16k_mono(clip)
            .map_err(|e| format!("{e} (Testdaten: spikes\\stt-bench\\RESULTS.md, „Ausführen“)"))?;
        println!(
            "  {:<45} {:>5.1} s  {}",
            clip.file_name().unwrap_or_default().to_string_lossy(),
            pcm.len() as f64 / SAMPLE_RATE as f64,
            expected_text(clip).unwrap_or_default()
        );
        audio.extend_from_slice(&pcm);
        audio.extend(comfort_noise(
            SAMPLE_RATE * args.num("pause-ms", 0) as usize / 1000,
            &mut seed,
        ));
    }
    audio.extend(comfort_noise(SAMPLE_RATE * 16 / 10, &mut seed));
    let audio_s = audio.len() as f64 / SAMPLE_RATE as f64;

    let engine = engine_choice(&args)?;
    println!("Engine: {engine:?}\n");
    let mut cfg = DictationConfig::new(engine, dev::model_paths().silero_vad(), ort_runtime());
    cfg.input = AudioInput::Samples {
        pcm: audio,
        realtime: !args.flag("fast"),
    };
    if args.flag("ptt") {
        cfg.settings.mode = Mode::PushToTalk;
    }

    let sampler = PeakSampler::start();
    let start = Instant::now();
    let (_dictation, events) = Dictation::start(cfg)?;
    let mut mem_loaded = None;
    let mut decode_ms = Vec::new();
    let mut latency_ms = Vec::new();
    let mut partials = 0;
    let mut load_ms = 0;
    let mut last_final_speech_end: Option<Instant> = None;
    let mut ready_after_speech: Option<u128> = None;
    for ev in events {
        match ev {
            DictationEvent::Listening { device } => {
                println!("{} Aufnahme läuft ({device})", stamp(start))
            }
            DictationEvent::EngineReady {
                engine,
                load_ms: ms,
            } => {
                load_ms = ms;
                mem_loaded = Some(memory_usage());
                println!(
                    "{} Engine bereit: {engine}, geladen in {ms} ms",
                    stamp(start)
                );
            }
            DictationEvent::Level(_) => {}
            DictationEvent::SpeechStarted => println!("{} Sprache erkannt", stamp(start)),
            DictationEvent::Partial { text, .. } => {
                partials += 1;
                println!("{}   … {text}", stamp(start));
            }
            DictationEvent::Final { text, timing, .. } => {
                decode_ms.push(timing.decode_ms);
                if let Some(l) = timing.latency_ms {
                    latency_ms.push(l);
                    last_final_speech_end =
                        Instant::now().checked_sub(std::time::Duration::from_millis(l as u64));
                }
                println!(
                    "{} FINAL ({:.1} s Audio, Rechnen {} ms, Sprechende → Text {}): {text}",
                    stamp(start),
                    timing.audio_ms as f64 / 1000.0,
                    timing.decode_ms,
                    timing.latency_ms.map_or("–".into(), |l| format!("{l} ms")),
                );
            }
            DictationEvent::ReadyToSend(text) => {
                ready_after_speech = last_final_speech_end.map(|t| t.elapsed().as_millis());
                println!("{} BEREIT ZUM SENDEN: {text}", stamp(start));
            }
            DictationEvent::NoSpeech => println!("{} Keine Sprache erkannt", stamp(start)),
            DictationEvent::Warning(w) => println!("{} Hinweis: {w}", stamp(start)),
            DictationEvent::Error(e) => println!("{} FEHLER: {e}", stamp(start)),
            DictationEvent::Ended => {
                println!("{} Beendet (Mikrofon zu, Modell entladen)", stamp(start));
                break;
            }
        }
    }
    let wall_s = start.elapsed().as_secs_f64();
    let mem_end = memory_usage();
    let (peak_ws, peak_private) = sampler.finish();

    println!("\n── Zusammenfassung ──");
    println!("Audio {audio_s:.1} s, Laufzeit {wall_s:.1} s");
    println!("Laden der Engine: {load_ms} ms (parallel zur Aufnahme)");
    println!("Partials: {partials}");
    println!(
        "Finals: {} – Rechenzeit Median {} ms",
        decode_ms.len(),
        median(&mut decode_ms)
    );
    if !latency_ms.is_empty() {
        println!(
            "Sprechende → Final-Text: Median {} ms (inkl. 600 ms Stille)",
            median(&mut latency_ms)
        );
    }
    if let Some(ms) = ready_after_speech {
        println!("Sprechende → Bereit zum Senden: {ms} ms (inkl. 1200 ms Stille)");
    }
    println!("RAM Start:            {}", fmt_mem(mem_start));
    if let Some(m) = mem_loaded {
        println!("RAM Engine geladen:   {}", fmt_mem(m));
    }
    println!("RAM Spitze:           Working Set {peak_ws:>6} MB, privat {peak_private:>6} MB");
    println!("RAM nach dem Ende:    {}", fmt_mem(mem_end));
    Ok(())
}
