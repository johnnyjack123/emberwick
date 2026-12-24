//! Measurements on the spike's synthetic data (`spikes/wakeword/testdata` in the
//! source checkout, not in the repository): the corpus mean, detection rate, false
//! triggers and trigger position, through the same detector and enrollment code the
//! runtime runs. Ignored tests; run in release:
//!
//! ```text
//! cargo test --profile ci -p emberwick-runtime wakeword::eval -- --ignored --nocapture --test-threads 1
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use serde_json::Value;

use emberwick_core::files;
use emberwick_speech::vad::SileroVad;

use super::detector::{Detector, Event, Models, Ring, SubSpec};
use super::enroll;
use super::features::{DIM, Features, Stream};
use super::matcher::{Template, normalize};

const RATE: usize = 16_000;

fn spikes_dir() -> Option<PathBuf> {
    files::init_for_tests();
    let here = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf);
    here.into_iter()
        .chain(emberwick_core::paths::dev_checkout())
        .map(|c| c.join("spikes"))
        .find(|s| files::probe(s.join("wakeword").join("testdata")).is_some())
}

/// The lists name files in the worktree the spike ran in; map them onto this checkout.
fn list(name: &str) -> Vec<PathBuf> {
    let Some(spikes) = spikes_dir() else {
        return Vec::new();
    };
    let text = files::read_to_string(spikes.join(r"wakeword\testdata\lists").join(name))
        .unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let i = l.find(r"\spikes\")?;
            Some(spikes.join(&l[i + r"\spikes\".len()..]))
        })
        .filter(|p| files::is_file(p))
        .collect()
}

fn models() -> Option<Models> {
    files::init_for_tests();
    let dir = emberwick_core::paths::models_dir();
    let ort = emberwick_core::paths::ort_dll();
    let env = emberwick_ort::environment(&ort).ok()?;
    let features = Features::load(&env, &dir.join(r"wakeword\openwakeword-0.5.1")).ok()?;
    let vad = SileroVad::load(&env, &dir.join(r"stt\silero-vad\silero_vad.onnx")).ok()?;
    Some(Models { features, vad })
}

fn second_vad() -> SileroVad {
    let dir = emberwick_core::paths::models_dir();
    let env = emberwick_ort::environment(&emberwick_core::paths::ort_dll()).unwrap();
    SileroVad::load(&env, &dir.join(r"stt\silero-vad\silero_vad.onnx")).unwrap()
}

fn load(path: &Path) -> Vec<f32> {
    emberwick_speech::wav::load_16k_mono(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
#[ignore = "needs the spike's test data; prints the mean for mean.rs"]
fn compute_mean() {
    let Some(mut m) = models() else {
        eprintln!("Modelle fehlen");
        return;
    };
    let files = list("mls_test.txt");
    assert!(!files.is_empty(), "MLS-Testdaten fehlen");
    let half = &files[..files.len() / 2];
    let mut sum = [0f64; DIM];
    let mut n = 0u64;
    // One continuous stream, like the spike's dump.
    let mut stream = Stream::new();
    for f in half {
        stream
            .push(&mut m.features, &load(f), |e| {
                for (s, v) in sum.iter_mut().zip(e) {
                    *s += *v as f64;
                }
                n += 1;
            })
            .unwrap();
    }
    let mean: Vec<String> = sum.iter().map(|s| format!("{:.6}", s / n as f64)).collect();
    println!("{} Dateien, {n} Vektoren", half.len());
    println!("pub const MEAN: [f32; DIM] = [{}];", mean.join(", "));
}

#[derive(Debug, Clone)]
struct Ev {
    start: usize,
    end: usize,
    voice: String,
    lang: String,
    src: String,
    cond: String,
    rate: String,
    pitch: String,
}

fn events(path: &Path) -> Vec<Ev> {
    let doc: Value = serde_json::from_str(&files::read_to_string(path).unwrap()).unwrap();
    doc["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let l = &e["labels"];
            let s = |k: &str| l[k].as_str().unwrap_or_default().to_string();
            Ev {
                start: e["start"].as_u64().unwrap() as usize,
                end: e["end"].as_u64().unwrap() as usize,
                voice: s("voice"),
                lang: s("lang"),
                src: s("src"),
                cond: s("cond"),
                rate: s("rate"),
                pitch: s("pitch"),
            }
        })
        .collect()
}

/// The spike's enrollment: clean takes at normal rate (three pitches) first.
fn enrollment(events: &[Ev], voice: &str) -> Vec<Ev> {
    let mut clean: Vec<Ev> = events
        .iter()
        .filter(|e| e.voice == voice && e.cond == "clean")
        .cloned()
        .collect();
    clean.sort_by_key(|e| match (e.rate.as_str(), e.pitch.as_str()) {
        ("1.0", _) => 0,
        (_, "+0%") => 1,
        _ => 2,
    });
    clean.truncate(3);
    clean
}

const THRESHOLDS: [f32; 3] = [0.45, 0.5, 0.55];

/// Detections per subscription: word end (sample) and confidence.
type Hits = BTreeMap<u32, Vec<(u64, f32)>>;

/// Runs the live detector over `pcm` with every subscription; detections per sub.
fn run(
    m: &mut Models,
    pcm: &[f32],
    subs: &[(u32, Vec<Template>, f32)],
) -> (Hits, f64, u64) {
    let ring = Mutex::new(Ring::default());
    let mut d = Detector::new(&mut m.vad, 0);
    d.set_subs(
        subs.iter()
            .map(|(id, t, th)| SubSpec {
                id: *id,
                templates: t.clone(),
                threshold: *th,
                test: false,
            })
            .collect(),
    );
    let mut out = Vec::new();
    let mut hits: Hits = BTreeMap::new();
    for chunk in pcm.chunks(1600) {
        ring.lock().unwrap().push(chunk, SystemTime::now());
        out.clear();
        d.process(m, &ring, chunk, &mut out).unwrap();
        for e in &out {
            if let Event::Detected {
                sub,
                confidence,
                word_end,
                ..
            } = *e
            {
                hits.entry(sub).or_default().push((word_end, confidence));
            }
        }
    }
    let open = d.open_samples as f64 / pcm.len().max(1) as f64;
    (hits, open, d.openings)
}

#[test]
#[ignore = "needs the spike's test data; minutes of CPU"]
fn detection_on_synthetic_streams() {
    let Some(mut m) = models() else {
        eprintln!("Modelle fehlen");
        return;
    };
    let Some(spikes) = spikes_dir() else {
        eprintln!("Testdaten fehlen");
        return;
    };
    let streams = spikes.join(r"wakeword\testdata\streams");
    let mut enroll_vad = second_vad();
    // Negatives: the second half of MLS (the first half gave the mean), noise, FLEURS.
    let mls = list("mls_test.txt");
    let mut negatives: Vec<(String, Vec<PathBuf>)> = vec![
        ("mls".into(), mls[mls.len() / 2..].to_vec()),
        ("noise".into(), list("noise_test.txt")),
        ("fleurs".into(), list("fleurs.txt")),
    ];
    if let Ok(only) = std::env::var("WAKEWORD_EVAL_NEG") {
        negatives.retain(|(n, _)| only.split(',').any(|o| o == n));
    }
    for key in ["jarvis", "pilo"] {
        let wav = streams.join(format!("pos_{key}.wav"));
        if !files::is_file(&wav) {
            continue;
        }
        let pcm = load(&wav);
        let evs = events(&streams.join(format!("pos_{key}.json")));
        let mut voices: Vec<String> = evs
            .iter()
            .filter(|e| e.src == "win" && (e.lang == "de" || e.lang == "en"))
            .map(|e| e.voice.clone())
            .collect();
        voices.sort();
        voices.dedup();
        // Templates per voice, through the runtime's enrollment.
        let mut subs = Vec::new();
        let mut enrolled: Vec<Vec<Ev>> = Vec::new();
        for (vi, voice) in voices.iter().enumerate() {
            let takes = enrollment(&evs, voice);
            let mut templates = Vec::new();
            for e in &takes {
                let a = e.start.saturating_sub(RATE);
                let mut audio = pcm[a..e.end.min(pcm.len())].to_vec();
                let mut seed = 7;
                audio.extend(emberwick_speech::wav::comfort_noise(
                    RATE * 6 / 10,
                    &mut seed,
                ));
                match enroll::take(&mut m.features, &mut enroll_vad, &audio).unwrap() {
                    Ok(t) => templates.push(Template(t.raw.iter().map(normalize).collect())),
                    Err(p) => println!("{key} {voice}: Aufnahme unbrauchbar ({})", p.id()),
                }
            }
            let frames: Vec<usize> = templates.iter().map(|t| t.0.len()).collect();
            println!("{key} {voice}: Vorlagen {frames:?}");
            for (ti, th) in THRESHOLDS.iter().enumerate() {
                subs.push(((vi * 10 + ti) as u32, templates.clone(), *th));
            }
            enrolled.push(takes);
        }
        let t0 = Instant::now();
        let (hits, open, openings) = run(&mut m, &pcm, &subs);
        println!(
            "{key}: Strom {:.1} min in {:.1} s, Gate offen {:.0} % ({openings}×)",
            pcm.len() as f64 / RATE as f64 / 60.0,
            t0.elapsed().as_secs_f64(),
            open * 100.0
        );
        let slack = RATE * 3 / 2;
        for (ti, th) in THRESHOLDS.iter().enumerate() {
            let (mut own, mut own_n, mut other, mut other_n, mut rest, mut rest_n) =
                (0, 0, 0, 0, 0, 0);
            let mut latency: Vec<f64> = Vec::new();
            for (vi, voice) in voices.iter().enumerate() {
                let h = hits
                    .get(&((vi * 10 + ti) as u32))
                    .cloned()
                    .unwrap_or_default();
                for e in &evs {
                    if enrolled[vi].iter().any(|x| x.start == e.start) {
                        continue;
                    }
                    let first = h
                        .iter()
                        .find(|(at, _)| *at as usize >= e.start && *at as usize <= e.end + slack);
                    let hit = first.is_some() as usize;
                    if &e.voice == voice {
                        own += hit;
                        own_n += 1;
                        if let Some((at, _)) = first {
                            latency.push((*at as f64 - e.end as f64) / RATE as f64 * 1000.0);
                        }
                    } else if e.src == "win" && (e.lang == "de" || e.lang == "en") {
                        other += hit;
                        other_n += 1;
                    } else {
                        rest += hit;
                        rest_n += 1;
                    }
                }
            }
            latency.sort_by(f64::total_cmp);
            let q = |p: f64| {
                latency
                    .get(((latency.len() as f64 - 1.0) * p).round() as usize)
                    .copied()
                    .unwrap_or(f64::NAN)
            };
            println!(
                "{key} Schwelle {th}: eigene Stimme {:.1} % ({own}/{own_n}), andere de+en {:.1} %, andere Sprachen {:.1} %, Auslösung nach Clipende p50 {:.0} ms / p90 {:.0} ms",
                100.0 * own as f64 / own_n.max(1) as f64,
                100.0 * other as f64 / other_n.max(1) as f64,
                100.0 * rest as f64 / rest_n.max(1) as f64,
                q(0.5),
                q(0.9)
            );
        }
        for (name, list) in &negatives {
            if list.is_empty() {
                continue;
            }
            let mut neg = Vec::new();
            for f in list {
                neg.extend(load(f));
            }
            let hours = neg.len() as f64 / RATE as f64 / 3600.0;
            let t0 = Instant::now();
            let (hits, open, _) = run(&mut m, &neg, &subs);
            for (ti, th) in THRESHOLDS.iter().enumerate() {
                let n: usize = (0..voices.len())
                    .map(|vi| hits.get(&((vi * 10 + ti) as u32)).map_or(0, Vec::len))
                    .sum();
                println!(
                    "{key} {name} ({hours:.2} h, Gate {:.0} %, {:.0} s) Schwelle {th}: {n} Fehlauslösungen bei {} Stimmen = {:.2} / h je Nutzer",
                    open * 100.0,
                    t0.elapsed().as_secs_f64(),
                    voices.len(),
                    n as f64 / (hours * voices.len() as f64)
                );
            }
        }
    }
}
