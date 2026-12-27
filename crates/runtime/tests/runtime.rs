//! End-to-end tests of the local AI runtime: `emberwick-runtime.exe` on pipe names of
//! their own (never the real one), with their own config and data folders and
//! the models of the installed app, started on demand like clients do.
//!
//! Run with `--nocapture` to see latency and memory figures. Tests that need
//! models or ONNX Runtime are skipped (with a note) when those are missing.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use emberwick_core::files::{self, Kind, TestDir};
use emberwick_core::test_assets;
use emberwick_runtime_client::protocol::{base64, code};
use emberwick_runtime_client::{Client, Error};

static NEXT: AtomicU32 = AtomicU32::new(0);

/// Messages are checked in German; without this the runtime would follow the
/// Windows display language, which is English on CI runners.
const GERMAN: &str = "[general]\nlanguage = \"de\"\n";

/// The source checkout with `spikes/` and `third_party/`: this one, or the main
/// checkout when running in a git worktree (`<main>\.claude\worktrees\<name>`).
fn checkout_with(sub: &str) -> Option<PathBuf> {
    files::init_for_tests();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let here = manifest.ancestors().nth(2).map(Path::to_path_buf);
    here.into_iter()
        .chain(emberwick_core::paths::dev_checkout())
        .find(|c| files::probe(c.join(sub)).is_some())
}

fn testdata(rel: &str) -> Option<PathBuf> {
    checkout_with(rel).map(|root| root.join(rel))
}

fn models_dir() -> PathBuf {
    emberwick_core::paths::models_dir()
}

fn ort_dll() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EMBERWICK_ORT_DLL").map(PathBuf::from) {
        return (files::probe(&p) == Some(Kind::File)).then_some(p);
    }
    let rel = r"third_party\onnxruntime-win-arm64-1.32.0\lib\onnxruntime.dll";
    checkout_with(rel).map(|root| root.join(rel))
}

/// A pipe name, config and data folder of its own; runtimes for it are started
/// the way the client library does it (on demand) and killed on drop.
struct Setup {
    pipe: String,
    dir: PathBuf,
    _tmp: TestDir,
    grace_ms: u32,
    started: Mutex<Vec<Child>>,
    /// Extra environment of the runtimes it starts.
    env: Vec<(String, String)>,
}

impl Setup {
    fn new(config: &str) -> Setup {
        Self::with_grace(config, 1500)
    }

    fn with_grace(config: &str, grace_ms: u32) -> Setup {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let name = format!("Emberwick.Test.{}.{n}", std::process::id());
        let tmp = TestDir::new(&format!("runtime-{n}"));
        let dir = tmp.path().to_path_buf();
        files::create_dirs(dir.join("config")).unwrap();
        files::create_dirs(dir.join("data")).unwrap();
        files::write(
            dir.join("config").join("config.toml"),
            format!("{GERMAN}{config}"),
        )
        .unwrap();
        Setup {
            pipe: format!(r"\\.\pipe\{name}"),
            dir,
            _tmp: tmp,
            grace_ms,
            started: Mutex::new(Vec::new()),
            env: Vec::new(),
        }
    }

    fn env(mut self, key: &str, value: impl Into<String>) -> Setup {
        self.env.push((key.to_string(), value.into()));
        self
    }

    fn command(&self) -> Command {
        let mut cmd = self.program();
        cmd.arg("--runtime");
        cmd
    }

    /// `emberwick-runtime.exe` with this setup's pipe, folders and environment.
    fn program(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_emberwick-runtime"));
        cmd.env("EMBERWICK_RUNTIME_PIPE", &self.pipe)
            .env("EMBERWICK_CONFIG_DIR", self.dir.join("config"))
            .env("EMBERWICK_DATA_DIR", self.dir.join("data"))
            .env("EMBERWICK_MODELS_DIR", models_dir())
            .env("EMBERWICK_RUNTIME_GRACE_MS", self.grace_ms.to_string())
            // Speech output plays into nothing: tests never make a sound.
            .env("EMBERWICK_TTS_SINK", "null")
            // The wake word listens to room noise unless a test gives it a file:
            // tests never open the microphone.
            .env("EMBERWICK_WAKEWORD_SOURCE", "silence");
        if let Some(dll) = ort_dll() {
            cmd.env("EMBERWICK_ORT_DLL", dll);
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        cmd
    }

    fn start(&self) -> Result<(), Error> {
        let child = self
            .command()
            .spawn()
            .map_err(|e| Error::Start(e.to_string()))?;
        self.started.lock().unwrap().push(child);
        Ok(())
    }

    /// Connects like a client program does: starts the runtime if needed.
    fn client(&self) -> Client {
        Client::connect_or_start(&self.pipe, Duration::from_secs(15), &mut || self.start())
            .unwrap_or_else(|e| panic!("Verbindung zu {} fehlgeschlagen: {e}", self.pipe))
    }

    fn connect(&self) -> Client {
        let mut c = self.client();
        c.hello("runtime-test").expect("hello");
        c
    }

    /// Waits until the runtime with `pid` has exited by itself; its exit code.
    fn wait_for_exit(&self, pid: u32, within: Duration) -> Option<i32> {
        let until = Instant::now() + within;
        while Instant::now() < until {
            let mut started = self.started.lock().unwrap();
            if let Some(child) = started.iter_mut().find(|c| c.id() == pid)
                && let Ok(Some(status)) = child.try_wait()
            {
                return status.code();
            }
            drop(started);
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        for child in self.started.lock().unwrap().iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn rpc_code(r: Result<Value, Error>) -> i64 {
    match r {
        Err(Error::Rpc { code, .. }) => code,
        other => panic!("JSON-RPC-Fehler erwartet, bekam {other:?}"),
    }
}

fn mb(bytes: &Value) -> String {
    format!("{:.1} MB", bytes.as_f64().unwrap_or(0.0) / 1_048_576.0)
}

fn status_memory(c: &mut Client) -> (Value, Value) {
    let s = c.call("runtime.status", json!({})).unwrap();
    (
        s["memory"]["private_bytes"].clone(),
        s["memory"]["working_set"].clone(),
    )
}

/// Opens the pipe without the client crate (and without its retry on
/// `ERROR_PIPE_BUSY`), as a simple client in any language would.
// A named pipe, not a file: outside what the guard is for.
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn raw(setup: &Setup) -> std::fs::File {
    drop(setup.client());
    // fsguard: allow(the runtime's named pipe, not a file)
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&setup.pipe)
        .expect("open pipe")
}

fn read_line(pipe: &mut std::fs::File) -> Value {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while pipe.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    serde_json::from_slice(&line).unwrap()
}

#[test]
fn protocol_errors_are_answered_and_the_connection_survives() {
    let setup = Setup::new("");
    let mut c = setup.connect();
    assert_eq!(
        rpc_code(c.call("gibt.es.nicht", json!({}))),
        code::METHOD_NOT_FOUND
    );
    assert_eq!(
        rpc_code(c.call("ocr.recognize", json!({}))),
        code::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(c.call("ocr.recognize", json!({"image": {"path": "relativ.png"}}))),
        code::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(c.call(
            "ocr.recognize",
            json!({"image": {"path": r"C:\gibt\es\nicht.png"}})
        )),
        code::INVALID_INPUT
    );
    assert_eq!(
        rpc_code(c.call(
            "stt.transcribe",
            json!({"audio": {"pcm16_base64": base64::encode(&[0u8; 3]), "sample_rate": 16000}})
        )),
        code::INVALID_INPUT
    );
    assert_eq!(
        rpc_code(c.call("runtime.hello", json!({"protocol": 99}))),
        code::UNSUPPORTED_PROTOCOL
    );
    let hello = c.call("runtime.hello", json!({"client": "x"})).unwrap();
    assert_eq!(hello["protocol"], 1);

    let mut pipe = raw(&setup);
    pipe.write_all(b"{kaputt\n").unwrap();
    assert_eq!(read_line(&mut pipe)["error"]["code"], code::PARSE_ERROR);
    pipe.write_all(b"[1]\n").unwrap();
    assert_eq!(read_line(&mut pipe)["error"]["code"], code::INVALID_REQUEST);
    // A notification gets no answer; the next request does (CRLF is fine).
    pipe.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"runtime.status\"}\r\n")
        .unwrap();
    pipe.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"s\",\"method\":\"runtime.status\"}\r\n")
        .unwrap();
    let reply = read_line(&mut pipe);
    assert_eq!(reply["id"], "s");
    assert!(reply["result"]["clients"].as_u64().unwrap() >= 2);
    // What the client called under its first name, refused or not, the most recent
    // first; as `x` it has called no module yet.
    let programs = reply["result"]["programs"].as_array().unwrap();
    assert_eq!(programs.len(), 1, "{programs:?}");
    assert_eq!(programs[0]["name"], "runtime-test");
    assert_eq!(programs[0]["modules"], json!(["stt", "ocr"]));
    // The connection goes by `x` now: a program is its name and folder.
    assert_eq!(programs[0]["connected"], false);
    assert!(programs[0]["last_ms"].as_u64().unwrap() > 0);

    // An oversized line is dropped with an error; the connection keeps working.
    let big = vec![b'x'; 64 * 1024 * 1024 + 10];
    pipe.write_all(&big).unwrap();
    pipe.write_all(b"\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"runtime.status\"}\n")
        .unwrap();
    assert_eq!(
        read_line(&mut pipe)["error"]["code"],
        code::MESSAGE_TOO_LARGE
    );
    assert_eq!(read_line(&mut pipe)["id"], 2);
}

#[test]
fn ocr_and_stt_end_to_end() {
    let models = models_dir();
    let ort = ort_dll().unwrap_or_else(|| PathBuf::from("onnxruntime.dll"));
    let (ocr, parakeet) = (
        models.join("ocr"),
        models.join(r"stt\parakeet-tdt-0.6b-v3-int8"),
    );
    let file = |rel: &str| testdata(rel).unwrap_or_else(|| PathBuf::from(rel));
    let screen = file(r"spikes\ocr-paddle\testdata\screen\screen150_dark.png");
    let crop = file(r"spikes\ocr-paddle\testdata\crop\screen100_sel900x300.png");
    let hedda1 = file(r"spikes\stt-bench\testdata\hedda\hedda_01.wav");
    let hedda2 = file(r"spikes\stt-bench\testdata\hedda\hedda_02.wav");
    if !test_assets::available(&[
        (test_assets::ORT, &ort),
        (test_assets::OCR_MODELS, &ocr),
        (test_assets::PARAKEET_MODEL, &parakeet),
        (test_assets::TEST_IMAGES, &screen),
        (test_assets::TEST_IMAGES, &crop),
        (test_assets::TEST_AUDIO, &hedda1),
        (test_assets::TEST_AUDIO, &hedda2),
    ]) {
        return;
    }
    let setup = Setup::new("[runtime.ocr]\nidle_s = 5\n[runtime.stt]\nidle_s = 5\n");
    let mut c = setup.connect();
    let status = c.call("runtime.status", json!({})).unwrap();
    let pid = status["pid"].as_u64().unwrap();
    assert_eq!(status["modules"]["ocr"]["state"], "idle");
    let (p, w) = status_memory(&mut c);
    println!(
        "Laufzeit ohne Modelle: privat {}, Working Set {}",
        mb(&p),
        mb(&w)
    );

    // OCR: cold from a path, warm from PNG bytes.
    let t = Instant::now();
    let r = c
        .call("ocr.recognize", json!({"image": {"path": crop}}))
        .unwrap();
    let cold = t.elapsed();
    assert_eq!(
        r["lines"][0]["text"],
        "https://docs.beispiel.de/anleitung/schritt-3?lang=de"
    );
    assert!(r["text"].as_str().unwrap().contains("Gebühr"));
    assert_eq!(
        (r["width"].as_u64(), r["height"].as_u64()),
        (Some(900), Some(300))
    );
    let first = &r["lines"][0];
    assert!(first["box"]["width"].as_f64().unwrap() > 100.0);
    assert!(first["confidence"].as_f64().unwrap() > 0.8);
    assert!(!first["words"].as_array().unwrap().is_empty());
    assert!(r["timing_ms"]["load"].as_u64().is_some(), "cold call loads");
    let png = base64::encode(&files::read(&crop).unwrap());
    let t = Instant::now();
    let warm_r = c
        .call("ocr.recognize", json!({"image": {"png_base64": png}}))
        .unwrap();
    let warm = t.elapsed();
    assert_eq!(warm_r["text"], r["text"]);
    assert!(
        warm_r["timing_ms"]["load"].is_null(),
        "warm call reuses the model"
    );
    println!(
        "ocr.recognize 900×300: kalt {} ms (Laden {} ms), warm {} ms",
        cold.as_millis(),
        r["timing_ms"]["load"],
        warm.as_millis()
    );
    let (p, w) = status_memory(&mut c);
    println!(
        "Laufzeit mit OCR geladen: privat {}, Working Set {}",
        mb(&p),
        mb(&w)
    );

    // A long OCR on one connection does not hold up status on another.
    let screen_job = {
        let pipe = setup.pipe.clone();
        let screen = screen.clone();
        std::thread::spawn(move || {
            let mut c = Client::connect_to(&pipe, Duration::from_secs(10)).unwrap();
            c.hello("runtime-test-screen").unwrap();
            let t = Instant::now();
            let r = c
                .call("ocr.recognize", json!({"image": {"path": screen}}))
                .unwrap();
            (t.elapsed(), r["lines"].as_array().unwrap().len())
        })
    };
    let until = Instant::now() + Duration::from_secs(10);
    let mut seen_busy = false;
    while Instant::now() < until && !screen_job.is_finished() {
        let t = Instant::now();
        let s = c.call("runtime.status", json!({})).unwrap();
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "status wartet auf die Erkennung"
        );
        if s["modules"]["ocr"]["active_requests"] == 1 {
            seen_busy = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (screen_time, screen_lines) = screen_job.join().unwrap();
    assert!(seen_busy, "status lief nie während der Erkennung");
    assert!(screen_lines > 20);
    println!(
        "ocr.recognize Bildschirm 150 %: {} ms, {screen_lines} Zeilen",
        screen_time.as_millis()
    );

    // STT: cold from a path with segment notifications, warm from raw PCM.
    let t = Instant::now();
    let r = c
        .call(
            "stt.transcribe",
            json!({"audio": {"path": hedda2}, "notify": true}),
        )
        .unwrap();
    let cold = t.elapsed();
    let text = r["text"].as_str().unwrap().to_lowercase();
    assert!(
        text.contains("bildschirm") && text.contains("zusammen"),
        "{text}"
    );
    let segments = c.take_notifications();
    assert!(!segments.is_empty());
    assert!(segments.iter().all(|n| n.method == "stt.segment"));
    assert_eq!(segments.len(), r["segments"].as_array().unwrap().len());
    assert!(
        r["segments"][0]["end_ms"].as_u64().unwrap()
            > r["segments"][0]["start_ms"].as_u64().unwrap()
    );
    let pcm = emberwick_speech::wav::load_16k_mono(&hedda1).unwrap();
    let bytes: Vec<u8> = pcm
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes())
        .collect();
    let t = Instant::now();
    let r2 = c
        .call(
            "stt.transcribe",
            json!({"audio": {"pcm16_base64": base64::encode(&bytes), "sample_rate": 16000}}),
        )
        .unwrap();
    let warm = t.elapsed();
    let text2 = r2["text"].as_str().unwrap().to_lowercase();
    assert!(
        text2.contains("wetter") && text2.contains("münchen"),
        "{text2}"
    );
    assert!(r2["timing_ms"]["load"].is_null());
    println!(
        "stt.transcribe: kalt {} ms (Laden {} ms, {} ms Audio), warm {} ms ({} ms Audio)",
        cold.as_millis(),
        r["timing_ms"]["load"],
        r["duration_ms"],
        warm.as_millis(),
        r2["duration_ms"]
    );
    let (p, w) = status_memory(&mut c);
    println!(
        "Laufzeit mit OCR und STT geladen: privat {}, Working Set {}",
        mb(&p),
        mb(&w)
    );

    // Both models go after their idle time (5 s) while the client stays connected.
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let s = c.call("runtime.status", json!({})).unwrap();
        if s["modules"]["ocr"]["state"] == "idle" && s["modules"]["stt"]["state"] == "idle" {
            println!(
                "Laufzeit nach dem Entladen: privat {}, Working Set {}",
                mb(&s["memory"]["private_bytes"]),
                mb(&s["memory"]["working_set"])
            );
            break;
        }
        assert!(Instant::now() < until, "Modelle wurden nicht entladen: {s}");
        std::thread::sleep(Duration::from_millis(250));
    }

    // Without clients the runtime exits and the pipe is gone; the next client
    // starts a new one.
    drop(c);
    let t = Instant::now();
    assert_eq!(
        setup.wait_for_exit(pid as u32, Duration::from_secs(15)),
        Some(0),
        "Laufzeit beendet sich nicht"
    );
    println!(
        "Laufzeit beendet sich {} ms nach dem letzten Client",
        t.elapsed().as_millis()
    );
    assert!(matches!(
        Client::connect_to(&setup.pipe, Duration::from_secs(1)),
        Err(Error::NotRunning { .. })
    ));
    let t = Instant::now();
    let mut c = setup.connect();
    println!(
        "Neustart bis zur ersten Antwort: {} ms",
        t.elapsed().as_millis()
    );
    let s = c.call("runtime.status", json!({})).unwrap();
    assert_ne!(s["pid"].as_u64().unwrap(), pid, "neue Laufzeit");
}

#[test]
fn modules_follow_their_switches() {
    let setup = Setup::new("[runtime.ocr]\nenabled = false\n");
    let mut c = setup.connect();
    let hello = c.call("runtime.hello", json!({})).unwrap();
    assert_eq!(hello["modules"]["ocr"]["state"], "disabled");
    assert_eq!(hello["modules"]["stt"]["methods"][0], "stt.transcribe");
    // Refused before the image is even read.
    assert_eq!(
        rpc_code(c.call(
            "ocr.recognize",
            json!({"image": {"path": r"C:\gibt\es\nicht.png"}})
        )),
        code::MODULE_DISABLED
    );
    let status = c.call("runtime.status", json!({})).unwrap();
    let ocr = &status["modules"]["ocr"];
    assert_eq!(
        (ocr["enabled"].as_bool(), ocr["loaded"].as_bool()),
        (Some(false), Some(false))
    );
    let off = format!("{} ausgeschaltet", emberwick_core::app::RUNTIME_DISPLAY_NAME);
    assert!(ocr["problem"].as_str().unwrap().contains(&off), "{ocr}");
    assert_eq!(status["modules"]["stt"]["enabled"], true);

    let list = c.call("runtime.modules", json!({})).unwrap();
    let ids: Vec<&str> = list["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["ocr", "stt", "embed", "index", "photos", "tts", "wakeword", "llm"]);
    // The language model: Foundry Local, which the runtime starts for every program.
    let llm = &list["modules"][7];
    assert_eq!((llm["methods"][0].as_str(), llm["enabled"].as_bool()), (Some("llm.endpoint"), Some(true)));
    assert_eq!(status["modules"]["llm"]["base_url"], "http://127.0.0.1:5273/v1");
    let stt = &list["modules"][1];
    assert_eq!(stt["name"]["de"], "Spracherkennung");
    assert!(
        stt["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "parakeet" && p["required"] == true)
    );

    // Switched on in the settings: the running runtime follows without a restart.
    files::write(setup.dir.join("config").join("config.toml"), GERMAN).unwrap();
    let status = c.call("runtime.status", json!({})).unwrap();
    assert_eq!(status["modules"]["ocr"]["enabled"], true);
    assert_ne!(status["modules"]["ocr"]["state"], "disabled");
}

#[test]
fn clients_that_start_it_at_once_share_one_runtime() {
    let setup = Setup::new("");
    // Every client finds no pipe and starts a runtime; one wins, the others exit.
    let pids: Vec<u64> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let setup = &setup;
                scope.spawn(move || {
                    let mut c = setup.client();
                    c.hello(&format!("parallel-{i}")).unwrap();
                    let pid = c.call("runtime.status", json!({})).unwrap()["pid"]
                        .as_u64()
                        .unwrap();
                    // Stay connected until all have asked.
                    std::thread::sleep(Duration::from_millis(500));
                    pid
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(pids.windows(2).all(|w| w[0] == w[1]), "{pids:?}");
    let winner = pids[0] as u32;
    let started: Vec<u32> = setup
        .started
        .lock()
        .unwrap()
        .iter()
        .map(Child::id)
        .collect();
    for pid in started.into_iter().filter(|&p| p != winner) {
        assert_eq!(
            setup.wait_for_exit(pid, Duration::from_secs(10)),
            Some(0),
            "zweite Laufzeit {pid}"
        );
    }
}

#[test]
fn a_client_never_gets_lost_while_the_runtime_comes_and_goes() {
    // A short grace period, and pauses around it: clients arrive while the
    // runtime is idle, while it stops accepting and while it exits.
    let setup = Setup::with_grace("", 200);
    let mut pids = Vec::new();
    for i in 0..30u64 {
        let mut c = setup.client();
        let s = c.call("runtime.status", json!({})).unwrap();
        pids.push(s["pid"].as_u64().unwrap());
        drop(c);
        std::thread::sleep(Duration::from_millis(150 + (i * 37) % 200));
    }
    pids.dedup();
    println!("30 Verbindungen, {} Laufzeit-Prozesse", pids.len());
    assert!(
        pids.len() > 1,
        "die Laufzeit beendete sich nie zwischendurch"
    );
}

/// The same, harder: several runtimes at once, and clients that come back in steps of
/// a millisecond around the moment their runtime exits.
#[test]
#[ignore = "hunts for races around the exit; starts some 300 runtimes"]
fn a_client_never_gets_lost_at_the_moment_the_runtime_exits() {
    const GRACE_MS: u64 = 100;
    let runtimes = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for t in 0..6u64 {
            let runtimes = &runtimes;
            scope.spawn(move || {
                let setup = Setup::with_grace("", GRACE_MS as u32);
                let mut last = 0;
                for i in 0..100u64 {
                    let mut c = setup.client();
                    let s = c
                        .call("runtime.status", json!({}))
                        .unwrap_or_else(|e| panic!("Laufzeit {t}, Verbindung {i}: {e:?}"));
                    let pid = s["pid"].as_u64().unwrap();
                    if pid != last {
                        runtimes.fetch_add(1, Ordering::Relaxed);
                        last = pid;
                    }
                    drop(c);
                    // The main loop's timer is only as fine as the system's (up to ~16 ms).
                    let step = (i * 7 + t * 5) % 30;
                    std::thread::sleep(Duration::from_millis(GRACE_MS - 5 + step));
                }
            });
        }
    });
    println!("600 Verbindungen, {} Laufzeit-Prozesse", runtimes.load(Ordering::Relaxed));
}

// ---------------------------------------------------------------------------
// Semantic search: approvals, consent, sync and search
// ---------------------------------------------------------------------------

/// A runtime for the index tests: no scheduled task, mains power, the test program
/// as the runtime manager, and the small model if it is there.
fn index_setup(consent_ms: u32) -> (Setup, bool) {
    let ort = ort_dll().unwrap_or_default();
    let e5 = models_dir().join(r"embed\multilingual-e5-small\model_quantized.onnx");
    let model = test_assets::available(&[(test_assets::ORT, &ort), (test_assets::EMBED_E5, &e5)]);
    let config = if model {
        "[runtime.embed]\nmodel = \"e5\"\n"
    } else {
        "[runtime.embed]\nenabled = false\n"
    };
    let setup = Setup::new(config)
        .env("EMBERWICK_INDEX_TASK", "off")
        .env("EMBERWICK_POWER", "ac")
        .env("EMBERWICK_CONSENT_TIMEOUT_MS", consent_ms.to_string())
        .env(
            "EMBERWICK_RUNTIME_MANAGER",
            std::env::current_exe().unwrap().display().to_string(),
        );
    (setup, model)
}

fn notes(dir: &Path) {
    for (rel, text) in [
        ("Rezepte/Brot.md", "# Brot\n\nSauerteig über Nacht gehen lassen, dann bei 250 Grad backen.\n"),
        ("Rezepte/Suppe.md", "# Suppe\n\nKürbis, Ingwer und Kokosmilch eine halbe Stunde köcheln.\n"),
        ("Reisen.md", "# Reisen\n\n## Norwegen\n\nFjorde, Fähren und Mitternachtssonne im Juni.\n"),
        ("Arbeit/Meeting.md", "# Projekt Alpha\n\nDas Kickoff mit dem Kunden ist am Montag um neun.\n"),
    ] {
        let p = dir.join(rel);
        files::create_dirs(p.parent().unwrap()).unwrap();
        files::write(&p, text).unwrap();
    }
}

fn app(setup: &Setup, name: &str) -> Client {
    let mut c = setup.client();
    c.hello(name).unwrap();
    c
}

/// The consent request the manager sees next.
fn next_request(manager: &mut Client) -> Value {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let list = manager.call("runtime.consent.list", json!({})).unwrap();
        if let Some(r) = list["requests"].as_array().and_then(|r| r.first()) {
            return r.clone();
        }
        assert!(Instant::now() < until, "keine Anfrage");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Asks for `folder` as `name` while the manager answers `allow`.
fn add_with_answer(setup: &Setup, client: &mut Client, folder: &Path, allow: bool) -> Result<Value, Error> {
    std::thread::scope(|s| {
        let asking = s.spawn(|| client.call("index.add_folder", json!({ "path": folder })));
        let mut manager = app(setup, "manager");
        let req = next_request(&mut manager);
        assert_eq!(req["kind"], "index.folder");
        assert!(req["expires_in_ms"].as_u64().unwrap() > 1000);
        let shown = req["folder"].as_str().unwrap().to_lowercase();
        assert_eq!(shown, files::long_path(folder).display().to_string().to_lowercase());
        manager
            .call("runtime.consent.answer", json!({ "id": req["id"], "allow": allow }))
            .unwrap();
        asking.join().unwrap()
    })
}

fn wait_ready(c: &mut Client, index: &str) -> Value {
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        let s = c.call("index.status", json!({ "index": index })).unwrap();
        if s["state"] == "ready" {
            return s;
        }
        assert!(Instant::now() < until, "Index wird nicht fertig: {s}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn result_paths(r: &Value) -> Vec<String> {
    r["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["relative_path"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn folders_need_consent_and_stay_with_their_program() {
    let (setup, model) = index_setup(20_000);
    let vault = TestDir::new("index-vault");
    notes(vault.path());
    let mut a = app(&setup, "app-a");

    // Another program may not answer for the user.
    let refused = std::thread::scope(|s| {
        let asking = s.spawn(|| a.call("index.add_folder", json!({ "path": vault.path() })));
        let mut manager = app(&setup, "manager");
        let req = next_request(&mut manager);
        assert_eq!(req["app"]["name"], "app-a");
        assert_eq!(
            req["app"]["exe"].as_str().unwrap().to_lowercase(),
            std::env::current_exe().unwrap().display().to_string().to_lowercase()
        );
        let out = setup
            .program()
            .args(["--rpc", "runtime.consent.answer"])
            .arg(json!({ "id": req["id"], "allow": true }).to_string())
            .output()
            .unwrap();
        let answer = String::from_utf8_lossy(&out.stdout).to_string();
        manager
            .call("runtime.consent.answer", json!({ "id": req["id"], "allow": true }))
            .unwrap();
        // Answered once: the id is used up.
        assert_eq!(
            rpc_code(manager.call("runtime.consent.answer", json!({ "id": req["id"], "allow": false }))),
            code::NOT_FOUND
        );
        (out.status.code(), answer, asking.join().unwrap().unwrap())
    });
    let (exit, answer, added) = refused;
    assert_eq!(exit, Some(1), "{answer}");
    assert!(answer.contains(&code::NOT_MANAGER.to_string()), "{answer}");
    assert_eq!((added["created"].as_bool(), added["approved"].as_str()), (Some(true), Some("now")));
    let id = added["index"].as_str().unwrap().to_string();

    // Approved once is approved: no second question.
    let again = a.call("index.add_folder", json!({ "path": vault.path() })).unwrap();
    assert_eq!((again["index"].as_str(), again["approved"].as_str()), (Some(id.as_str()), Some("before")));
    assert_eq!(a.call("index.list", json!({})).unwrap()["indexes"].as_array().unwrap().len(), 1);

    // Another program sees none of it, and a user who says no is final.
    let mut b = app(&setup, "app-b");
    assert!(b.call("index.list", json!({})).unwrap()["indexes"].as_array().unwrap().is_empty());
    assert_eq!(rpc_code(b.call("index.status", json!({ "index": id }))), code::NOT_APPROVED);
    let none = b.call("index.search", json!({ "query": "Brot", "mode": "keyword" })).unwrap();
    assert!(none["results"].as_array().unwrap().is_empty() && none["indexes"].as_array().unwrap().is_empty());
    assert_eq!(
        rpc_code(b.call("index.search", json!({ "query": "Brot", "folder": vault.path() }))),
        code::NOT_APPROVED
    );
    assert_eq!(
        rpc_code(add_with_answer(&setup, &mut b, vault.path(), false)),
        code::CONSENT_DENIED
    );
    assert_eq!(rpc_code(b.call("index.sync", json!({ "index": id }))), code::NOT_APPROVED);
    // (Every client of this test is the manager; the next test has none.)

    if model {
        let s = wait_ready(&mut a, &id);
        assert_eq!(s["files"], 4);
        assert!(s["synced_at"].as_i64().unwrap() > 0);
        let r = a.search("Wie backe ich Brot?", json!({})).unwrap();
        assert_eq!(result_paths(&r)[0], "Rezepte/Brot.md", "{r}");
        let top = &r["results"][0];
        assert!(top["synced_at"].as_i64().unwrap() > 0);
        assert!(top["path"].as_str().unwrap().ends_with(r"Rezepte\Brot.md"));
        assert!(top["snippet"].as_str().unwrap().contains("Sauerteig"));
        println!("Suche (e5): {} ms", r["timing_ms"]);
        let v = a.embed(&["Brot backen", "Sauerteig"], true).unwrap();
        assert_eq!((v.len(), v[0].len()), (2, 384));
        let norm: f32 = v[0].iter().map(|x| x * x).sum();
        assert!((norm - 1.0).abs() < 1e-3);

        let r = a.call("index.search", json!({ "query": "Fjorde", "mode": "keyword" })).unwrap();
        assert_eq!(result_paths(&r)[0], "Reisen.md");
        assert_eq!(r["results"][0]["heading"], "Norwegen");
        let r = a.call("index.search", json!({ "query": "Fähren im Urlaub", "mode": "hybrid" })).unwrap();
        assert_eq!(result_paths(&r)[0], "Reisen.md");
        // A subfolder of an approved folder narrows the search.
        let r = a
            .call("index.search", json!({ "query": "Urlaub im Norden", "folder": vault.join("Rezepte") }))
            .unwrap();
        assert!(result_paths(&r).iter().all(|p| p.starts_with("Rezepte/")), "{r}");
        // A folder that holds an approved one searches that one.
        let around = vault.path().parent().unwrap();
        let r = a
            .call("index.search", json!({ "query": "Fjorde", "mode": "keyword", "folder": around }))
            .unwrap();
        assert_eq!(result_paths(&r)[0], "Reisen.md", "{r}");
        assert_eq!(r["indexes"][0]["index"], id.as_str());

        // A deleted note is not offered, even before the next sync.
        files::delete_file(vault.join(r"Rezepte\Brot.md")).unwrap();
        let r = a.call("index.search", json!({ "query": "Brot backen" })).unwrap();
        assert!(!result_paths(&r).contains(&"Rezepte/Brot.md".to_string()), "{r}");
        let queued = a.call("index.sync", json!({})).unwrap();
        assert_eq!(queued["indexes"][0], id.as_str());
        let mut notified = false;
        let until = Instant::now() + Duration::from_secs(60);
        while Instant::now() < until && !notified {
            let _ = a.call("runtime.status", json!({}));
            notified = a
                .take_notifications()
                .iter()
                .any(|n| n.method == "index.progress" && n.params["phase"] == "done");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(notified, "index.progress meldet das Ende");
        assert_eq!(wait_ready(&mut a, &id)["files"], 3);
    } else {
        eprintln!("multilingual-e5-small fehlt; Suche übersprungen");
    }

    // The manager sees and revokes approvals; with the last one the index goes.
    let mut manager = app(&setup, "manager");
    let list = manager.call("runtime.approvals.list", json!({})).unwrap();
    let folder = &list["folders"][0];
    assert_eq!(folder["index"], id.as_str());
    assert_eq!(folder["apps"].as_array().unwrap().len(), 1);
    assert_eq!(folder["apps"][0]["via"], "consent");
    let own_dir = std::env::current_exe().unwrap().parent().unwrap().display().to_string();
    assert_eq!(folder["apps"][0]["dir"].as_str().unwrap().to_lowercase(), own_dir.to_lowercase());
    let db = setup.dir.join("data").join("index").join(format!("{id}.db"));
    assert!(files::is_file(&db));
    let revoked = manager
        .call("runtime.approvals.revoke", json!({ "index": id, "app": folder["apps"][0] }))
        .unwrap();
    assert_eq!((revoked["revoked"].as_u64(), revoked["index_deleted"].as_bool()), (Some(1), Some(true)));
    assert!(a.call("index.list", json!({})).unwrap()["indexes"].as_array().unwrap().is_empty());
    let until = Instant::now() + Duration::from_secs(10);
    while files::is_file(&db) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!files::is_file(&db), "the database goes with the last approval");
}

#[test]
fn consent_times_out_and_folders_are_checked() {
    let (setup, _) = index_setup(1500);
    let vault = TestDir::new("index-timeout");
    notes(vault.path());
    let mut a = app(&setup, "app-a");
    let started = Instant::now();
    assert_eq!(
        rpc_code(a.call("index.add_folder", json!({ "path": vault.path() }))),
        code::CONSENT_TIMEOUT
    );
    assert!(started.elapsed() >= Duration::from_millis(1500));
    assert!(a.call("index.list", json!({})).unwrap()["indexes"].as_array().unwrap().is_empty());

    for (path, want) in [
        ("Notizen", code::INVALID_PARAMS),
        (r"C:\", code::INVALID_PARAMS),
        (r"C:\gibt\es\nicht", code::INVALID_INPUT),
    ] {
        assert_eq!(rpc_code(a.call("index.add_folder", json!({ "path": path }))), want, "{path}");
    }
    // The runtime's own data is never indexed: its databases would index themselves.
    let data = setup.dir.join("data");
    assert_eq!(rpc_code(a.call("index.add_folder", json!({ "path": data }))), code::INVALID_PARAMS);
    assert_eq!(rpc_code(a.call("index.add_folder", json!({ "path": setup.dir }))), code::INVALID_PARAMS);
    assert_eq!(rpc_code(a.call("index.search", json!({ "query": "" }))), code::INVALID_PARAMS);
    assert_eq!(
        rpc_code(a.call("index.search", json!({ "query": "x", "mode": "fuzzy" }))),
        code::INVALID_PARAMS
    );

    // Without a manager nobody can say yes.
    let (setup, _) = index_setup(20_000);
    let setup = setup.env("EMBERWICK_RUNTIME_MANAGER", r"C:\gibt\es\nicht\manager.exe");
    let mut a = app(&setup, "app-a");
    assert_eq!(
        rpc_code(a.call("index.add_folder", json!({ "path": vault.path() }))),
        code::CONSENT_UNAVAILABLE
    );
    assert_eq!(rpc_code(a.call("runtime.consent.list", json!({}))), code::NOT_MANAGER);
    assert_eq!(rpc_code(a.call("runtime.approvals.list", json!({}))), code::NOT_MANAGER);
    assert_eq!(
        rpc_code(a.call("runtime.approvals.revoke", json!({ "index": "0" }))),
        code::NOT_MANAGER
    );

    // The development switch approves without asking, and says so.
    let (setup, _) = index_setup(20_000);
    let setup = setup
        .env("EMBERWICK_RUNTIME_MANAGER", r"C:\gibt\es\nicht\manager.exe")
        .env("EMBERWICK_DEV_AUTO_APPROVE", "1");
    let mut a = app(&setup, "app-a");
    let added = a.add_folder(vault.path()).unwrap();
    assert_eq!(added["approved"], "now");
    let id = added["index"].as_str().unwrap();
    let removed = a.call("index.remove", json!({ "index": id })).unwrap();
    assert_eq!(removed["index_deleted"], true);
    assert_eq!(rpc_code(a.call("index.remove", json!({ "index": id }))), code::NOT_APPROVED);
}

/// The runtime manager's dialog flow against the real runtime: the request it was started
/// for comes first, "Erlauben" approves the folder for exactly that program, closing the
/// dialog denies the one still waiting, and the manager can sync any indexed folder.
#[test]
fn the_manager_dialog_answers_requests_in_turn() {
    use emberwick_runtime_client::consent::{ConsentQueue, Decision};
    let (setup, _) = index_setup(20_000);
    let first = TestDir::new("index-dialog-a");
    let second = TestDir::new("index-dialog-b");
    notes(first.path());
    notes(second.path());
    let mut a = app(&setup, "app-a");
    let mut b = app(&setup, "app-b");
    let mut manager = app(&setup, "emberwick-runtime-manager");

    let (shown, answers) = std::thread::scope(|s| {
        let asking_a = s.spawn(|| a.call("index.add_folder", json!({ "path": first.path() })));
        let id = next_request(&mut manager)["id"].as_str().unwrap().to_string();
        let asking_b = s.spawn(|| b.call("index.add_folder", json!({ "path": second.path() })));
        let until = Instant::now() + Duration::from_secs(15);
        while manager.call("runtime.consent.list", json!({})).unwrap()["requests"]
            .as_array()
            .unwrap()
            .len()
            < 2
        {
            assert!(Instant::now() < until, "zweite Anfrage kommt nicht");
            std::thread::sleep(Duration::from_millis(50));
        }
        // What `--consent <id>` does: that request first, the other one waits behind it.
        let mut dialog = ConsentQueue::load(&mut manager, Some(&id), Instant::now()).unwrap();
        let shown = dialog.current().unwrap().clone();
        assert_eq!(shown.id, id);
        assert_eq!(dialog.waiting(), 1);
        assert_eq!(dialog.answer(&mut manager, true).unwrap(), Decision::Allowed);
        assert!(dialog.close(&mut manager).is_empty());
        assert_eq!(dialog.decisions()[1].1, Decision::Closed);
        (shown, (asking_a.join().unwrap(), asking_b.join().unwrap()))
    });
    assert_eq!(shown.app_name, "app-a");
    assert_eq!(
        shown.app_exe.to_lowercase(),
        std::env::current_exe().unwrap().display().to_string().to_lowercase()
    );
    assert_eq!(
        shown.folder.to_lowercase(),
        files::long_path(first.path()).display().to_string().to_lowercase()
    );
    let (added, refused) = answers;
    let added = added.unwrap();
    assert_eq!(added["approved"], "now");
    assert_eq!(rpc_code(refused), code::CONSENT_DENIED);
    let id = added["index"].as_str().unwrap().to_string();

    // The folder is approved for app-a only, and the manager sees it under its program.
    assert_eq!(a.call("index.list", json!({})).unwrap()["indexes"][0]["index"], id.as_str());
    assert!(b.call("index.list", json!({})).unwrap()["indexes"].as_array().unwrap().is_empty());
    let list = manager.call("runtime.approvals.list", json!({})).unwrap();
    let folders = list["folders"].as_array().unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0]["apps"][0]["name"], "app-a");

    // "Jetzt abgleichen" in the manager: any indexed folder. Other programs only their own.
    let any = |id: &str| json!({ "index": id, "any_app": true });
    let queued = manager.call("index.sync", any(&id)).unwrap();
    assert_eq!(queued["indexes"][0], id.as_str());
    assert_eq!(rpc_code(b.call("index.sync", json!({ "index": id }))), code::NOT_APPROVED);
    assert_eq!(rpc_code(manager.call("index.sync", any("0000"))), code::NOT_FOUND);
    // After the first scan the manager also learns how large the index is.
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let list = manager.call("runtime.approvals.list", json!({})).unwrap();
        let folder = &list["folders"][0];
        if folder["db_bytes"].as_u64().is_some_and(|n| n > 0) {
            break;
        }
        assert!(Instant::now() < until, "keine Indexgröße: {folder}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---------------------------------------------------------------------------
// Speech output
// ---------------------------------------------------------------------------

/// Calls `runtime.status` until a `tts.done` for `utterance` arrived; all
/// notifications seen until then.
fn until_done(c: &mut Client, utterance: &str) -> Vec<emberwick_runtime_client::Notification> {
    let until = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    while Instant::now() < until {
        c.call("runtime.status", json!({})).unwrap();
        seen.extend(c.take_notifications());
        if seen
            .iter()
            .any(|n| n.method == "tts.done" && n.params["utterance"] == utterance)
        {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("kein tts.done für {utterance}: {seen:?}");
}

fn done_reason(seen: &[emberwick_runtime_client::Notification], utterance: &str) -> String {
    seen.iter()
        .find(|n| n.method == "tts.done" && n.params["utterance"] == utterance)
        .map(|n| n.params["reason"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default()
}

#[test]
fn speech_output_streams_queues_stops_and_writes_files() {
    let setup = Setup::new("");
    let mut c = setup.connect();
    let hello = c.call("runtime.hello", json!({})).unwrap();
    assert_eq!(hello["modules"]["tts"]["state"], "idle");
    let voices = c.call("tts.voices", json!({ "lang": "de" })).unwrap();
    let german = voices["defaults"]["de"].as_str().map(str::to_string);
    if !test_assets::present(
        test_assets::ONECORE_DE,
        "deutsche Windows-Stimme",
        german.is_some(),
    ) {
        return;
    }
    assert!(
        voices["voices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["language"].as_str().unwrap().starts_with("de"))
    );

    // Streamed: the first part, then the rest, with the voice per language a program
    // chose (a voice that is gone falls back to the automatic one).
    let t = Instant::now();
    let r = c
        .call(
            "tts.speak",
            json!({
                "text": "# Titel\n\nErster Satz. Zweiter Satz mit 3 °C.",
                "final": false,
                "voices": { "de": german, "en": "onecore:en-US:Niemand" },
            }),
        )
        .unwrap();
    let u = r["utterance"].as_str().unwrap().to_string();
    c.call(
        "tts.append",
        json!({ "utterance": u, "text": "\n\n- Punkt eins\n", "final": true, "voices": { "de": german } }),
    )
    .unwrap();
    let seen = until_done(&mut c, &u);
    println!("tts.speak bis tts.done: {} ms", t.elapsed().as_millis());
    let texts: Vec<&str> = seen
        .iter()
        .filter(|n| n.method == "tts.segment" && n.params["utterance"] == u.as_str())
        .map(|n| n.params["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        [
            "Titel.",
            "Erster Satz.",
            "Zweiter Satz mit drei Grad Celsius.",
            "Punkt eins."
        ]
    );
    assert_eq!(done_reason(&seen, &u), "end");
    let segment = seen.iter().find(|n| n.method == "tts.segment").unwrap();
    assert_eq!(segment.params["voice"].as_str(), german.as_deref());
    assert_eq!(segment.params["lang"], "de");
    let status = c.call("runtime.status", json!({})).unwrap();
    assert_eq!(status["modules"]["tts"]["state"], "loaded");
    assert_eq!(
        rpc_code(c.call("tts.append", json!({ "utterance": u, "text": "zu spät" }))),
        code::INVALID_INPUT
    );

    // A new utterance replaces the running one unless it queues.
    let long = "Ein langer Satz, der eine ganze Weile dauert. ".repeat(30);
    let first = c.call("tts.speak", json!({ "text": long })).unwrap()["utterance"]
        .as_str()
        .unwrap()
        .to_string();
    let second = c.call("tts.speak", json!({ "text": long })).unwrap()["utterance"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = until_done(&mut c, &first);
    assert_eq!(done_reason(&seen, &first), "replaced");
    let stopped = c.call("tts.stop", json!({})).unwrap();
    assert_eq!(stopped["stopped"], 1);
    let seen = until_done(&mut c, &second);
    assert_eq!(done_reason(&seen, &second), "stopped");
    assert_eq!(
        rpc_code(c.call("tts.pause", json!({}))),
        code::INVALID_INPUT,
        "nothing to pause"
    );

    // Into a file.
    let wav = setup.dir.join("data").join("vorlesen.wav");
    let r = c
        .call(
            "tts.speak",
            json!({ "text": "Das steht in der Datei.", "output": { "path": wav } }),
        )
        .unwrap();
    assert!(r["duration_ms"].as_u64().unwrap() > 300, "{r}");
    assert_eq!(r["segments"][0]["text"], "Das steht in der Datei.");
    let bytes = files::read(&wav).unwrap();
    assert_eq!(&bytes[..4], b"RIFF");

    // Without a call waiting: whatever has arrived, never blocking.
    let u = c.call("tts.speak", json!({ "text": "Kurz und gut." })).unwrap()["utterance"]
        .as_str()
        .unwrap()
        .to_string();
    let until = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    while !seen
        .iter()
        .any(|n: &emberwick_runtime_client::Notification| n.method == "tts.done" && n.params["utterance"] == u.as_str())
    {
        assert!(Instant::now() < until, "{seen:?}");
        let t = Instant::now();
        seen.extend(c.poll_notifications().unwrap());
        assert!(t.elapsed() < Duration::from_millis(500), "poll_notifications wartet");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(seen.iter().any(|n| n.method == "tts.segment"), "{seen:?}");
}

/// The local voices, when the models folder has their packages: george speaks both
/// languages, each sentence of a mixed answer in its own, and the model is freed when idle.
#[test]
fn local_voices_read_each_sentence_in_its_language() {
    let dir = models_dir();
    let ort = ort_dll().unwrap_or_default();
    let flow = |lang: &str| dir.join(format!(r"tts\pocket-{lang}\flow_lm_int8.onnx"));
    if !test_assets::available(&[
        (test_assets::ORT, &ort),
        (test_assets::POCKET_TTS, &dir.join(r"tts\pocket-mimi\mimi_decoder.onnx")),
        (test_assets::POCKET_TTS, &flow("de")),
        (test_assets::POCKET_TTS, &flow("en")),
    ]) {
        return;
    }
    let setup = Setup::new("[runtime.tts]\nidle_s = 2\n");
    let mut c = setup.connect();
    let voices = c.call("tts.voices", json!({})).unwrap();
    assert_eq!(voices["defaults"]["de"], "pocket:de-DE:george", "{voices}");
    assert_eq!(voices["defaults"]["en"], "pocket:en-US:george", "{voices}");

    let wav = setup.dir.join("data").join("gemischt.wav");
    let text = "Ich habe die Datei gefunden. The meeting starts at nine tomorrow morning. \
                Danach kannst du sie öffnen.";
    let r = c
        .call("tts.speak", json!({ "text": text, "format": "text", "output": { "path": wav } }))
        .unwrap();
    let spoken: Vec<(&str, &str)> = r["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["lang"].as_str().unwrap(), s["voice"].as_str().unwrap()))
        .collect();
    assert_eq!(
        spoken,
        [("de", "pocket:de-DE:george"), ("en", "pocket:en-US:george"), ("de", "pocket:de-DE:george")],
        "{r}"
    );
    assert_eq!(r["sample_rate"], 24_000);
    assert!(r["duration_ms"].as_u64().unwrap() > 3_000, "{r}");

    // Played (into nothing): the sentence starts before it is fully computed.
    let u = c.call("tts.speak", json!({ "text": "Das ist ein kurzer Test." })).unwrap()["utterance"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = until_done(&mut c, &u);
    assert_eq!(done_reason(&seen, &u), "end");
    assert!(seen.iter().any(|n| n.method == "tts.segment" && n.params["voice"] == "pocket:de-DE:george"));

    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let s = c.call("runtime.status", json!({})).unwrap();
        if s["modules"]["tts"]["state"] == "idle" {
            break;
        }
        assert!(Instant::now() < until, "tts bleibt geladen: {s}");
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// User plus kernel time the process has used so far.
fn cpu_time(pid: u32) -> Duration {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let ticks = |f: &FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    // SAFETY: plain queries on a handle that is closed right after.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return Duration::ZERO;
        };
        let (mut c, mut e, mut k, mut u) = Default::default();
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return Duration::ZERO;
        }
        Duration::from_nanos((ticks(&k) + ticks(&u)) * 100)
    }
}

/// Waits on a subscriber connection (on a thread, so a missing notification fails
/// the test instead of hanging it) until `pick` accepts one.
fn notification_where(
    client: Client,
    timeout: Duration,
    pick: impl Fn(&emberwick_runtime_client::Notification) -> bool + Send + 'static,
) -> (Client, Option<emberwick_runtime_client::Notification>) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut client = client;
        loop {
            match client.wait_notification() {
                Ok(n) if pick(&n) => {
                    let _ = tx.send((client, Some(n)));
                    return;
                }
                Ok(_) => {}
                Err(_) => {
                    let _ = tx.send((client, None));
                    return;
                }
            }
        }
    });
    rx.recv_timeout(timeout).expect("keine Benachrichtigung in der Zeit")
}

/// The consent requests the manager's dialog sees next, answered in order: one per
/// entry of `answers` (the kind it must be, allow or deny). Returns them as shown.
fn answer_requests(setup: &Setup, answers: &[(&str, bool)]) -> Vec<Value> {
    let mut dialog = app(setup, "dialog");
    let mut seen: Vec<Value> = Vec::new();
    for (kind, allow) in answers {
        let until = Instant::now() + Duration::from_secs(20);
        let req = loop {
            let list = dialog.call("runtime.consent.list", json!({})).unwrap();
            let open = list["requests"].as_array().and_then(|r| {
                r.iter()
                    .find(|q| q["answered"] == false && !seen.iter().any(|s| s["id"] == q["id"]))
                    .cloned()
            });
            if let Some(r) = open {
                break r;
            }
            assert!(Instant::now() < until, "keine Anfrage {kind}");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(req["kind"], *kind, "{req}");
        dialog
            .call("runtime.consent.answer", json!({ "id": req["id"], "allow": allow }))
            .unwrap();
        seen.push(req);
    }
    seen
}

/// A wake word runtime: wake word audio from `source`, the test program as the manager.
fn wake_setup(source: &str) -> Setup {
    Setup::new("[runtime.wakeword]\nidle_s = 5\n")
        .env("EMBERWICK_WAKEWORD_SOURCE", source)
        .env("EMBERWICK_WAKEWORD_SPEED", "1")
        .env("EMBERWICK_CONSENT_TIMEOUT_MS", "20000")
        .env(
            "EMBERWICK_RUNTIME_MANAGER",
            std::env::current_exe().unwrap().display().to_string(),
        )
}

/// First and last sample of a clip above a quiet level (10 ms windows), as a VAD would
/// see a clean recording.
fn speech_bounds(pcm: &[f32]) -> (usize, usize) {
    let loud: Vec<usize> = pcm
        .chunks(160)
        .enumerate()
        .filter(|(_, w)| (w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32).sqrt() > 0.01)
        .map(|(i, _)| i * 160)
        .collect();
    (loud[0], loud[loud.len() - 1] + 160)
}

#[test]
fn wakeword_enrolls_detects_and_hands_over_what_follows() {
    let models = models_dir();
    let ort = ort_dll().unwrap_or_else(|| PathBuf::from("onnxruntime.dll"));
    let vad = models.join(r"stt\silero-vad\silero_vad.onnx");
    let oww = models.join(r"wakeword\openwakeword-0.5.1\embedding_model.onnx");
    let tts = testdata(r"spikes\wakeword\testdata\tts\win")
        .unwrap_or_else(|| PathBuf::from(r"spikes\wakeword\testdata\tts\win"));
    let clip = |name: &str| tts.join("pilo").join(format!("Hedda_{name}.wav"));
    let command = tts.join(r"cmd\Hedda_1.0.wav");
    let pillow = |rate: &str| tts.join("conf_pilo").join(format!("06_Hedda_{rate}.wav"));
    if !test_assets::available(&[
        (test_assets::ORT, &ort),
        (test_assets::VAD_MODEL, &vad),
        (test_assets::WAKEWORD_MODELS, &oww),
        (test_assets::WAKEWORD_AUDIO, &clip("1.0_+10%")),
        (test_assets::WAKEWORD_AUDIO, &command),
        (test_assets::WAKEWORD_AUDIO, &pillow("0.9")),
    ]) {
        return;
    }
    let load = |path: &Path| {
        let _grant = files::grant_read(path).unwrap();
        emberwick_speech::wav::load_16k_mono(path).unwrap()
    };
    // The stream the runtime "hears" in real time: room noise, a take of the phrase it
    // was not enrolled with, right after it a question, more noise.
    let tmp = TestDir::new("wakeword-stream");
    let stream = tmp.path().join("stream.wav");
    let mut seed = 7;
    let mut pcm = emberwick_speech::wav::comfort_noise(16_000 * 2, &mut seed);
    let take: Vec<f32> = load(&clip("1.0_+10%")).iter().map(|s| s * 0.9).collect();
    let (a, b) = speech_bounds(&take);
    let (phrase_start, phrase_end) = (pcm.len() + a, pcm.len() + b);
    pcm.extend(&take[..b]);
    pcm.extend(emberwick_speech::wav::comfort_noise(16_000 * 3 / 10, &mut seed));
    let question = load(&command);
    let (qa, qb) = speech_bounds(&question);
    let (question_start, question_end) = (pcm.len(), pcm.len() + qb - qa);
    pcm.extend(&question[qa..qb]);
    pcm.extend(emberwick_speech::wav::comfort_noise(16_000 * 6, &mut seed));
    emberwick_speech::wav::save_16k_mono(&stream, &pcm).unwrap();
    // What the runtime's ring holds: the file as read back, in 16 bit.
    let heard: Vec<i16> = {
        let _grant = files::grant_read(&stream).unwrap();
        emberwick_speech::wav::load_16k_mono(&stream)
            .unwrap()
            .iter()
            .map(|s| (s.clamp(-1.0, 1.0) * 32_767.0) as i16)
            .collect()
    };

    let setup = wake_setup(&stream.to_string_lossy());
    // The app records, as its wake word page does.
    let mut c = app(&setup, "Emberwick");
    let check = c.call("wakeword.check", json!({ "phrase": "Hey Pilo" })).unwrap();
    assert_eq!(check["length"], "short", "{check}");
    assert_eq!(
        rpc_code(c.call("wakeword.subscribe", json!({ "phrase": "Hey Pilo" }))),
        code::NOT_FOUND,
        "no recordings yet"
    );

    // Enrollment: three takes from files, of which nothing but features is kept.
    let samples: Vec<Value> = ["1.0_+0%", "0.85_+0%", "1.2_+0%"]
        .iter()
        .map(|n| json!({ "path": clip(n) }))
        .collect();
    let t = Instant::now();
    let r = c
        .call("wakeword.add_samples", json!({ "phrase": "Hey  Pilo", "samples": samples }))
        .unwrap();
    println!("Aufnahmen geprüft und gespeichert in {:?}", t.elapsed());
    assert_eq!(r["stored"], 3, "{r}");
    assert!(r["takes"].as_array().unwrap().iter().all(|t| t["ok"] == true), "{r}");
    assert_eq!(r["similar"], json!([]), "the only phrase: {r}");
    let id = r["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 16);
    let list = c.call("wakeword.phrases", json!({})).unwrap();
    let mine = &list["phrases"][0];
    assert_eq!(mine["phrase"], "Hey Pilo", "{list}");
    assert_eq!(mine["editable"], true);
    assert_eq!(mine["details"]["takes"], 3);
    assert_eq!(mine["details"]["sensitivity"], "normal");
    // Recording it does not mean listening to it: that needs the user's consent too.
    assert_eq!(mine["consents"], json!({ "notify": false, "audio": false }));

    // A phrase that sounds like it is pointed out while recording.
    let pillows: Vec<Value> = ["0.9", "1.1"].iter().map(|r| json!({ "path": pillow(r) })).collect();
    let r = c
        .call("wakeword.add_samples", json!({ "phrase": "Pillow", "samples": pillows, "dry_run": true }))
        .unwrap();
    assert_eq!(r["stored"], 0);
    assert_eq!(r["similar"][0]["id"], id.as_str(), "{r}");
    assert!(r["similar"][0]["similarity"].as_f64().unwrap() >= 0.45, "{r}");
    assert!(r["similar_message"].as_str().unwrap().contains("„Hey Pilo“"), "{r}");
    println!("„Pillow“ klingt wie „Hey Pilo“: {}", r["similar"][0]["similarity"]);

    // The background process subscribes for the assistant: being told, and the
    // audio after the phrase, each asked on its own.
    let mut sub = app(&setup, "Emberwick");
    let (r, asked) = std::thread::scope(|s| {
        let subscribing =
            s.spawn(|| sub.call("wakeword.subscribe", json!({ "id": id, "audio": true })));
        let asked = answer_requests(&setup, &[("wakeword.notify", true), ("wakeword.audio", true)]);
        (subscribing.join().unwrap().unwrap(), asked)
    });
    assert_eq!(asked[0]["phrase"], json!({ "id": id, "name": "Hey Pilo" }));
    assert_eq!(asked[0]["app"]["name"], "Emberwick");
    assert_eq!(r["consents"], json!({ "notify": true, "audio": true }), "{r}");
    let threshold = r["threshold"].as_f64().unwrap();
    let pid = sub.call("runtime.status", json!({})).unwrap()["pid"].as_u64().unwrap() as u32;
    let cpu0 = (cpu_time(pid), Instant::now());
    let (sub, detected) =
        notification_where(sub, Duration::from_secs(20), |n| n.method == "wakeword.detected");
    let d = detected.expect("Weckwort nicht erkannt").params;
    let cpu1 = (cpu_time(pid), Instant::now());
    let (private, ws) = status_memory(&mut c);
    println!(
        "Erkannt: Sicherheit {} (Schwelle {threshold}), Latenz {} ms; \
         Laufzeit beim Zuhören: privat {}, Working Set {}, CPU {:.1} % eines Kerns",
        d["confidence"],
        d["latency_ms"],
        mb(&private),
        mb(&ws),
        100.0 * (cpu1.0 - cpu0.0).as_secs_f64() / (cpu1.1 - cpu0.1).as_secs_f64()
    );
    assert!(d["confidence"].as_f64().unwrap() >= threshold, "{d}");
    assert_eq!(d["phrase"], "Hey Pilo");
    assert_eq!(d["id"], id.as_str());
    assert!(d["latency_ms"].as_u64().unwrap() < 1500, "{d}");

    // Another program may not take it: the detection is the subscriber's program's.
    let mut other = app(&setup, "anderes-programm");
    assert_eq!(rpc_code(other.call("wakeword.take_audio", json!({}))), code::NOT_FOUND);

    // The pill takes what was said after the phrase, once: from where the phrase ended,
    // with the whole question.
    std::thread::sleep(Duration::from_millis(2500));
    let audio = c.call("wakeword.take_audio", json!({})).unwrap();
    assert_eq!(audio["detection"], d["detection"]);
    assert_eq!(audio["phrase"], "Hey Pilo");
    let bytes = base64::decode(audio["pcm16_base64"].as_str().unwrap()).unwrap();
    let got: Vec<i16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    let at = heard
        .windows(64)
        .position(|w| w == &got[..64])
        .expect("Ton nicht im Strom gefunden");
    let ms = |n: usize| n as f64 / 16.0;
    println!(
        "Übergabe ab {:.0} ms im Strom: Phrase {:.0}–{:.0} ms, Frage ab {:.0} ms ({:+.0} ms zum Ende der Phrase)",
        ms(at),
        ms(phrase_start),
        ms(phrase_end),
        ms(question_start),
        ms(at) - ms(phrase_end)
    );
    // Never the phrase (at most a sliver of its last sound), never a cut question.
    assert!(at + 16 * 160 >= phrase_end, "{} ms zu früh", ms(phrase_end - at));
    assert!(at <= question_start, "{} ms der Frage fehlen", ms(at - question_start));
    assert!(at + got.len() >= question_end, "Frage nicht ganz dabei");
    let span = audio["end_ms"].as_u64().unwrap() - audio["start_ms"].as_u64().unwrap();
    assert!((span as f64 - ms(got.len())).abs() < 50.0, "{span} vs {}", ms(got.len()));
    assert_eq!(audio["start_ms"], audio["word_end_ms"]);
    assert_eq!(
        rpc_code(c.call("wakeword.take_audio", json!({}))),
        code::NOT_FOUND,
        "only once"
    );

    // A pause by another connection reaches the subscriber; closing it resumes.
    c.call("wakeword.pause", json!({})).unwrap();
    let (sub, paused) = notification_where(sub, Duration::from_secs(5), |n| {
        n.method == "wakeword.state" && n.params["state"] == "paused"
    });
    assert_eq!(paused.unwrap().params["reason"], "paused");
    c.call("wakeword.resume", json!({})).unwrap();

    // The pill closed without a question: a probable false trigger.
    c.call(
        "wakeword.feedback",
        json!({ "detection": d["detection"], "false_trigger": true }),
    )
    .unwrap();
    let stats = c.call("wakeword.stats", json!({ "id": id, "days": 7 })).unwrap();
    assert_eq!(stats["detections"], 1, "{stats}");
    assert_eq!(stats["false_triggers"], 1, "{stats}");
    assert_eq!(rpc_code(other.call("wakeword.stats", json!({ "id": id }))), code::NOT_APPROVED);
    let log = files::read_to_string(
        setup.dir.join(r"data\modules\wakeword\triggers.jsonl"),
    )
    .unwrap();
    assert!(log.contains("\"confidence\"") && !log.contains("pcm"), "{log}");

    // In the manager: who listens with which consents. Taking back the audio leaves the
    // subscription; taking back being told ends it.
    let mut manager = app(&setup, emberwick_core::app::RUNTIME_MANAGER_CLIENT_NAME);
    let all = manager.call("runtime.wakeword.list", json!({})).unwrap();
    let p = &all["phrases"][0];
    assert_eq!(p["phrase"], "Hey Pilo", "{all}");
    assert_eq!(p["recorded_by"]["name"], "Emberwick");
    assert_eq!(p["detections_7d"], 1);
    assert_eq!(p["apps"][0]["name"], "Emberwick");
    assert_eq!(p["apps"][0]["consents"], json!(["notify", "audio"]));
    assert_eq!(p["apps"][0]["listening"], true);
    let app_json = p["apps"][0].clone();
    let r = manager
        .call(
            "runtime.wakeword.revoke",
            json!({ "id": id, "app": app_json, "consent": "audio" }),
        )
        .unwrap();
    assert_eq!(r["revoked"], 1);
    let mine = &c.call("wakeword.phrases", json!({})).unwrap()["phrases"][0];
    assert_eq!(mine["consents"], json!({ "notify": true, "audio": false }), "{mine}");
    manager
        .call("runtime.wakeword.revoke", json!({ "id": id, "app": app_json }))
        .unwrap();
    let (_sub, stopped) = notification_where(sub, Duration::from_secs(5), |n| {
        n.method == "wakeword.state" && n.params["state"] == "stopped"
    });
    assert_eq!(stopped.unwrap().params["reason"], "revoked");
    let p = &manager.call("runtime.wakeword.list", json!({})).unwrap()["phrases"][0];
    assert_eq!(p["apps"], json!([]), "{p}");

    // Only the program it was recorded with deletes it.
    assert_eq!(rpc_code(other.call("wakeword.delete", json!({ "id": id }))), code::NOT_APPROVED);
    let r = c.call("wakeword.delete", json!({ "id": id })).unwrap();
    assert_eq!(r["deleted"], 1);
    assert_eq!(
        rpc_code(c.call("wakeword.subscribe", json!({ "id": id }))),
        code::NOT_FOUND
    );
}

/// Several phrases, each with its own consents, and phrases from before they belonged
/// to the user. Needs no speech: the recordings are written as a version 1 file.
#[test]
fn wakeword_phrases_belong_to_the_user_and_each_program_asks() {
    let models = models_dir();
    let ort = ort_dll().unwrap_or_else(|| PathBuf::from("onnxruntime.dll"));
    let vad = models.join(r"stt\silero-vad\silero_vad.onnx");
    let oww = models.join(r"wakeword\openwakeword-0.5.1\embedding_model.onnx");
    if !test_assets::available(&[
        (test_assets::ORT, &ort),
        (test_assets::VAD_MODEL, &vad),
        (test_assets::WAKEWORD_MODELS, &oww),
    ]) {
        return;
    }
    let setup = wake_setup("silence");
    // Two recordings of the old kind: one by the app (this test program's folder),
    // one by a tool somewhere else.
    let take = |seed: u32| {
        let mut x = seed;
        let mut bytes = Vec::new();
        for _ in 0..12 * 96 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            bytes.extend_from_slice(&((x >> 16) as f32 / 65_536.0 - 0.5).to_le_bytes());
        }
        json!({ "speech_ms": 700, "embeddings": base64::encode(&bytes) })
    };
    let here = std::env::current_exe().unwrap();
    let program = format!("emberwick|{}", here.parent().unwrap().display()).to_lowercase();
    let dir = setup.dir.join(r"data\modules\wakeword");
    files::create_dirs(&dir).unwrap();
    files::write(
        dir.join("enrollments.json"),
        json!({ "version": 1, "enrollments": [
            { "program": program, "phrase": "hey jarvis", "display": "Hey Jarvis",
              "created_ms": 10, "takes": [take(1), take(2), take(3)] },
            { "program": r"tool|c:\tools", "phrase": "hallo rechner", "display": "Hallo Rechner",
              "created_ms": 20, "takes": [take(4), take(5), take(6)] },
        ]})
        .to_string(),
    )
    .unwrap();

    // The app sees both, may change the one it recorded, and may use neither yet.
    let mut emberwick = app(&setup, "Emberwick");
    let list = emberwick.call("wakeword.phrases", json!({})).unwrap();
    let phrases = list["phrases"].as_array().unwrap();
    assert_eq!(phrases.len(), 2, "{list}");
    let id_of = |name: &str| {
        phrases.iter().find(|p| p["phrase"] == name).unwrap()["id"].as_str().unwrap().to_string()
    };
    let (jarvis, rechner) = (id_of("Hey Jarvis"), id_of("Hallo Rechner"));
    let editable = |name: &str| phrases.iter().find(|p| p["phrase"] == name).unwrap()["editable"].clone();
    assert_eq!(editable("Hey Jarvis"), true);
    assert_eq!(editable("Hallo Rechner"), false);
    assert!(phrases.iter().all(|p| p["consents"] == json!({ "notify": false, "audio": false })));
    assert!(phrases.iter().find(|p| p["phrase"] == "Hallo Rechner").unwrap().get("details").is_none());
    let stored = files::read_to_string(dir.join("enrollments.json")).unwrap();
    assert!(stored.contains("\"version\":2"), "{stored}");

    // Without asking: refused. Asking: the user says no, then yes.
    let mut plugin = app(&setup, "obsidian-plugin");
    assert_eq!(
        rpc_code(plugin.call("wakeword.subscribe", json!({ "id": jarvis, "ask": false }))),
        code::NOT_APPROVED
    );
    let ask = |client: &mut Client, params: Value, answers: &[(&str, bool)]| {
        std::thread::scope(|s| {
            let asking = s.spawn(|| client.call("wakeword.request", params));
            let shown = answer_requests(&setup, answers);
            (asking.join().unwrap(), shown)
        })
    };
    let (r, shown) = ask(&mut plugin, json!({ "id": jarvis }), &[("wakeword.notify", false)]);
    assert_eq!(rpc_code(r), code::CONSENT_DENIED);
    assert_eq!(shown[0]["app"]["name"], "obsidian-plugin");
    assert_eq!(shown[0]["phrase"]["name"], "Hey Jarvis");
    let (r, _) = ask(&mut plugin, json!({ "id": jarvis }), &[("wakeword.notify", true)]);
    assert_eq!(r.unwrap()["consents"], json!({ "notify": true, "audio": false }));
    // The audio is a question of its own; being told is not asked again.
    let (r, _) = ask(&mut plugin, json!({ "id": jarvis, "audio": true }), &[("wakeword.audio", false)]);
    assert_eq!(r.unwrap()["consents"], json!({ "notify": true, "audio": false }));
    let (r, _) = ask(&mut plugin, json!({ "id": jarvis, "audio": true }), &[("wakeword.audio", true)]);
    assert_eq!(r.unwrap()["consents"], json!({ "notify": true, "audio": true }));
    // The other phrase is asked for on its own.
    let (r, shown) = ask(&mut plugin, json!({ "id": rechner }), &[("wakeword.notify", false)]);
    assert_eq!(rpc_code(r), code::CONSENT_DENIED);
    assert_eq!(shown[0]["phrase"]["name"], "Hallo Rechner");
    // The app has asked for nothing: what the plugin got is the plugin's.
    assert_eq!(
        rpc_code(emberwick.call("wakeword.subscribe", json!({ "id": jarvis, "ask": false }))),
        code::NOT_APPROVED
    );

    // Two programs on one phrase share its detector; each is told.
    let r = plugin
        .call("wakeword.subscribe", json!({ "id": jarvis, "ask": false, "audio": true }))
        .unwrap();
    assert_eq!(r["consents"], json!({ "notify": true, "audio": true }));
    // Testing silences everybody else: only for whoever may change the phrase.
    assert_eq!(
        rpc_code(plugin.call("wakeword.subscribe", json!({ "id": jarvis, "test": true }))),
        code::NOT_APPROVED
    );
    let mut manager = app(&setup, emberwick_core::app::RUNTIME_MANAGER_CLIENT_NAME);
    let all = manager.call("runtime.wakeword.list", json!({})).unwrap();
    let j = all["phrases"].as_array().unwrap().iter().find(|p| p["id"] == jarvis.as_str()).unwrap();
    assert_eq!(j["apps"][0]["name"], "obsidian-plugin", "{all}");
    assert_eq!(j["apps"][0]["listening"], true);
    assert_eq!(j["apps"][0]["consents"], json!(["notify", "audio"]));

    // Sensitivity is the phrase's, set by whoever may change it.
    assert_eq!(
        rpc_code(plugin.call("wakeword.update", json!({ "id": jarvis, "sensitivity": "strict" }))),
        code::NOT_APPROVED
    );
    let r = emberwick
        .call("wakeword.update", json!({ "id": jarvis, "sensitivity": "strict" }))
        .unwrap();
    assert_eq!(r["details"]["threshold"], 0.55);
    // The manager may change any phrase and needs no consent; the app may not delete the tool's.
    assert_eq!(
        rpc_code(emberwick.call("wakeword.delete", json!({ "id": rechner }))),
        code::NOT_APPROVED
    );
    let r = manager.call("wakeword.subscribe", json!({ "id": rechner, "ask": false })).unwrap();
    assert_eq!(r["consents"], json!({ "notify": true, "audio": true }));
    manager.call("wakeword.unsubscribe", json!({})).unwrap();
    // Testing on its wake word page asks nobody, not even for a phrase another
    // program recorded: no dialog opens over the window the user is testing in.
    let r = manager.call("wakeword.subscribe", json!({ "id": rechner, "test": true })).unwrap();
    assert_eq!(r["consents"], json!({ "notify": true, "audio": true }));
    manager.call("wakeword.unsubscribe", json!({})).unwrap();
    assert_eq!(manager.call("runtime.consent.list", json!({})).unwrap()["requests"], json!([]));
    manager.call("wakeword.update", json!({ "id": rechner, "sensitivity": "sensitive" })).unwrap();
    assert_eq!(manager.call("wakeword.delete", json!({ "id": rechner })).unwrap()["deleted"], 1);

    // Deleting a phrase ends who listens for it.
    emberwick.call("wakeword.delete", json!({ "id": jarvis })).unwrap();
    let (_plugin, stopped) = notification_where(plugin, Duration::from_secs(5), |n| {
        n.method == "wakeword.state" && n.params["state"] == "stopped"
    });
    assert_eq!(stopped.unwrap().params["reason"], "deleted");
    assert_eq!(emberwick.call("wakeword.phrases", json!({})).unwrap()["phrases"], json!([]));
}

/// What listening costs when nobody speaks: room noise in real time.
#[test]
fn wakeword_listening_costs_little() {
    let models = models_dir();
    let ort = ort_dll().unwrap_or_else(|| PathBuf::from("onnxruntime.dll"));
    let vad = models.join(r"stt\silero-vad\silero_vad.onnx");
    let oww = models.join(r"wakeword\openwakeword-0.5.1\embedding_model.onnx");
    let clips = testdata(r"spikes\wakeword\testdata\tts\win\pilo")
        .unwrap_or_else(|| PathBuf::from(r"spikes\wakeword\testdata\tts\win\pilo"));
    let clip = |name: &str| clips.join(format!("Katja_{name}.wav"));
    if !test_assets::available(&[
        (test_assets::ORT, &ort),
        (test_assets::VAD_MODEL, &vad),
        (test_assets::WAKEWORD_MODELS, &oww),
        (test_assets::WAKEWORD_AUDIO, &clip("1.0_+0%")),
    ]) {
        return;
    }
    let setup = wake_setup("silence");
    // The manager's own test needs no consent, so nothing has to answer a dialog.
    let mut c = app(&setup, emberwick_core::app::RUNTIME_MANAGER_CLIENT_NAME);
    let samples: Vec<Value> = ["1.0_+0%", "0.85_+0%", "1.2_+0%"]
        .iter()
        .map(|n| json!({ "path": clip(n) }))
        .collect();
    let id = c
        .call("wakeword.add_samples", json!({ "phrase": "Hey Pilo", "samples": samples }))
        .unwrap()["id"]
        .clone();
    let pid = c.call("runtime.status", json!({})).unwrap()["pid"].as_u64().unwrap() as u32;
    c.call("wakeword.subscribe", json!({ "id": id })).unwrap();
    // Past the start, then a stretch of plain listening.
    std::thread::sleep(Duration::from_secs(2));
    let cpu0 = (cpu_time(pid), Instant::now());
    std::thread::sleep(Duration::from_secs(10));
    let cpu1 = (cpu_time(pid), Instant::now());
    let status = c.call("runtime.status", json!({})).unwrap();
    assert_eq!(status["modules"]["wakeword"]["listening"]["state"], "listening", "{status}");
    let cpu = 100.0 * (cpu1.0 - cpu0.0).as_secs_f64() / (cpu1.1 - cpu0.1).as_secs_f64();
    println!(
        "Zuhören ohne Sprache: privat {}, Working Set {}, CPU {cpu:.1} % eines Kerns",
        mb(&status["memory"]["private_bytes"]),
        mb(&status["memory"]["working_set"])
    );
    assert!(
        status["memory"]["private_bytes"].as_f64().unwrap() < 120.0 * 1_048_576.0,
        "{status}"
    );
    assert!(cpu < 25.0, "{cpu}");
    // Unsubscribing lets the runtime go idle; models unload after idle_s.
    let r = c.call("wakeword.unsubscribe", json!({})).unwrap();
    assert_eq!(r["removed"], 1);
}

// ---------------------------------------------------------------------------
// Photo search: photo folders, consent per kind, sync and search
// ---------------------------------------------------------------------------

/// The photo model, if it is there.
fn photo_model() -> bool {
    let ort = ort_dll().unwrap_or_default();
    let dir = models_dir().join(r"photos\siglip2-b16-224");
    test_assets::available(&[
        (test_assets::ORT, &ort),
        (test_assets::PHOTO_MODEL, &dir.join("vision_model_q4.onnx")),
        (test_assets::PHOTO_MODEL, &dir.join("text_model_q4g8.onnx")),
        (test_assets::PHOTO_MODEL, &dir.join("tokenizer.json")),
    ])
}

/// Photos from `spikes/photo-search/testdata` (XM3600, gitignored), by what they show.
const PHOTOS: &[(&str, &str)] = &[
    ("katze", "0bb03b3cad0efb39"),
    ("katze", "3b953530d59d434c"),
    ("katze", "897b96f7eb5410d8"),
    ("hund", "16207a8b9ad43c91"),
    ("hund", "1c2a29feb56cfcb6"),
    ("hund", "24f7e68bc3c4c614"),
    ("pizza", "059bbdbdb843af6a"),
    ("pizza", "291471b91ff1b6d7"),
    ("pizza", "d5ae45239b54251a"),
    ("fahrrad", "0f2358e793950ca0"),
    ("fahrrad", "1554f6fd493281ec"),
    ("berge", "0c96676d3cc5df27"),
    ("berge", "05ab8cb823b8df06"),
    ("auto", "02c2d738fbe1b585"),
    ("auto", "06c5f87181c30e00"),
];

/// Copies the test photos into `dir` (as `<what>/<id>.jpg`); false if they are missing.
fn copy_photos(dir: &Path) -> bool {
    let Some(images) = testdata(r"spikes\photo-search\testdata\images") else {
        return test_assets::available(&[(test_assets::PHOTO_IMAGES, Path::new(r"spikes\photo-search\testdata\images"))]);
    };
    for (what, id) in PHOTOS {
        let src = images.join(format!("{id}.jpg"));
        if !test_assets::available(&[(test_assets::PHOTO_IMAGES, &src)]) {
            return false;
        }
        let dst = dir.join(what).join(format!("{id}.jpg"));
        files::create_dirs(dst.parent().unwrap()).unwrap();
        files::write(&dst, files::read(&src).unwrap()).unwrap();
    }
    true
}

fn wait_photos_ready(c: &mut Client, index: &str, within: Duration) -> Value {
    let until = Instant::now() + within;
    loop {
        let s = c.call("index.status", json!({ "index": index })).unwrap();
        if s["state"] == "ready" && s["photos"]["photos"].as_u64().unwrap_or(0) > 0 {
            return s;
        }
        assert!(Instant::now() < until, "Fotoindex wird nicht fertig: {s}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Asks for `folder`'s `kind` as the client while the manager answers `allow`; the
/// request the manager saw, and the answer the client got.
fn add_kind_with_answer(
    setup: &Setup,
    client: &mut Client,
    folder: &Path,
    kind: &str,
    allow: bool,
) -> (Value, Result<Value, Error>) {
    std::thread::scope(|s| {
        let asking = s.spawn(|| client.call("index.add_folder", json!({ "path": folder, "kind": kind })));
        let mut manager = app(setup, "manager");
        let req = next_request(&mut manager);
        manager
            .call("runtime.consent.answer", json!({ "id": req["id"], "allow": allow }))
            .unwrap();
        (req, asking.join().unwrap())
    })
}

/// An approval names notes or photos; each needs its own yes, and searches only see
/// what was approved. Runs without the photo model (the photos then wait).
#[test]
fn photo_folders_need_their_own_consent() {
    let (setup, model) = index_setup(20_000);
    let folder = TestDir::new("photo-consent");
    notes(folder.path());
    files::write(folder.join("bild.png"), b"kein Bild").unwrap();
    let mut a = app(&setup, "app-a");

    let (req, added) = add_kind_with_answer(&setup, &mut a, folder.path(), "notes", true);
    assert_eq!(req["content"], "notes");
    let added = added.unwrap();
    let id = added["index"].as_str().unwrap().to_string();
    assert_eq!(added["content"], json!(["notes"]));
    assert!(added.get("photos").is_none(), "photos only for programs that may see them");

    // Photos of the same folder are a new question.
    let (req, added) = add_kind_with_answer(&setup, &mut a, folder.path(), "photos", true);
    assert_eq!(req["content"], "photos");
    let added = added.unwrap();
    assert_eq!((added["index"].as_str(), added["approved"].as_str()), (Some(id.as_str()), Some("now")));
    assert_eq!(added["content"], json!(["notes", "photos"]));
    let again = a.call("index.add_folder", json!({ "path": folder.path(), "kind": "photos" })).unwrap();
    assert_eq!(again["approved"], "before");
    assert_eq!(
        rpc_code(a.call("index.add_folder", json!({ "path": folder.path(), "kind": "videos" }))),
        code::INVALID_PARAMS
    );

    // Another program: photos refused, so it sees nothing.
    let mut b = app(&setup, "app-b");
    let (req, refused) = add_kind_with_answer(&setup, &mut b, folder.path(), "photos", false);
    assert_eq!((req["content"].as_str(), rpc_code(refused)), (Some("photos"), code::CONSENT_DENIED));
    assert!(b.call("index.list", json!({})).unwrap()["indexes"].as_array().unwrap().is_empty());

    // Kinds of a search.
    for bad in [json!("video"), json!([]), json!(["note", 3])] {
        assert_eq!(
            rpc_code(a.call("index.search", json!({ "query": "x", "kind": bad, "mode": "keyword" }))),
            code::INVALID_PARAMS,
            "{bad}"
        );
    }
    let s = wait_until_scanned(&mut a, &id);
    assert_eq!(s["photos"]["photos"], 1, "{s}");
    let r = a
        .call("index.search", json!({ "query": "Sauerteig", "kind": ["note", "photo"], "mode": "keyword" }))
        .unwrap();
    assert_eq!(r["kinds"], json!(["note", "photo"]));
    assert!(r["results"].as_array().unwrap().iter().all(|h| h["kind"] == "note"), "{r}");
    // Without an embedding model the sync reads no notes: their chunks follow the
    // model's tokenizer.
    if model {
        assert_eq!(result_paths(&r).first().map(String::as_str), Some("Rezepte/Brot.md"));
    }
    let r = a.call("index.search", json!({ "query": "Sauerteig", "kind": "photo", "mode": "keyword" })).unwrap();
    assert!(r["results"].as_array().unwrap().is_empty(), "{r}");

    // Giving up photos keeps the notes; the manager sees what each program may read.
    let mut manager = app(&setup, "manager");
    let list = manager.call("runtime.approvals.list", json!({})).unwrap();
    assert_eq!(list["folders"][0]["apps"][0]["content"], json!(["notes", "photos"]));
    let removed = a.call("index.remove", json!({ "index": id, "kind": "photos" })).unwrap();
    assert_eq!(removed["index_deleted"], false);
    let listed = a.call("index.list", json!({})).unwrap();
    assert_eq!(listed["indexes"][0]["content"], json!(["notes"]));
    let r = a.call("index.search", json!({ "query": "Brot", "kind": "photo", "mode": "keyword" })).unwrap();
    assert!(r["indexes"].as_array().unwrap().is_empty(), "{r}");
    let revoked = manager
        .call("runtime.approvals.revoke", json!({ "index": id, "app": list["folders"][0]["apps"][0], "kind": "notes" }))
        .unwrap();
    assert_eq!(revoked["index_deleted"], true);
}

/// Waits until a sync has read the folder (finished or waiting for the model).
fn wait_until_scanned(c: &mut Client, index: &str) -> Value {
    // Long: runtimes of tests running at once sync in background mode, with the
    // lowest I/O priority, and load their models slowly next to each other.
    let until = Instant::now() + Duration::from_secs(240);
    loop {
        let s = c.call("index.status", json!({ "index": index })).unwrap();
        let busy = s["state"] == "syncing" || s["state"] == "queued" || s["state"] == "new";
        if !busy {
            return s;
        }
        assert!(Instant::now() < until, "Abgleich endet nicht: {s}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Real photos, the real model: found by what they show, in German and English, tagged,
/// similar photos, and a deleted photo leaves the results.
#[test]
fn photos_are_found_by_what_they_show() {
    if !photo_model() {
        return;
    }
    let folder = TestDir::new("photo-search");
    if !copy_photos(folder.path()) {
        return;
    }
    files::write(folder.join("notiz.md"), "# Katze\n\nDiese Notiz ist für die Fotosuche unsichtbar.\n").unwrap();
    let setup = Setup::new("[runtime.embed]\nenabled = false\n")
        .env("EMBERWICK_INDEX_TASK", "off")
        .env("EMBERWICK_POWER", "ac")
        .env("EMBERWICK_DEV_AUTO_APPROVE", "1")
        .env("EMBERWICK_RUNTIME_MANAGER", r"C:\gibt\es\nicht\manager.exe");
    let mut a = app(&setup, "app-a");
    let started = Instant::now();
    let added = a.call("index.add_folder", json!({ "path": folder.path(), "kind": "photos" })).unwrap();
    let id = added["index"].as_str().unwrap().to_string();
    let s = wait_photos_ready(&mut a, &id, Duration::from_secs(400));
    println!("Fotoindex: {} in {} ms", s["photos"], started.elapsed().as_millis());
    assert_eq!(s["photos"]["embedded"], PHOTOS.len());
    assert!(s.get("files").is_none(), "notes are not read for a photo-only folder");
    assert_eq!(s["photo_model_ready"], true);

    let search = |a: &mut Client, query: &str| -> Vec<String> {
        let r = a.call("index.search", json!({ "query": query, "kind": "photo", "k": 3 })).unwrap();
        println!("{query}: {} ms Text, {:?}", r["timing_ms"]["embed_photo"], result_paths(&r));
        assert!(r["results"].as_array().unwrap().iter().all(|h| h["kind"] == "photo"));
        result_paths(&r).iter().map(|p| p.split('/').next().unwrap().to_string()).collect()
    };
    for (query, want) in [("Katze", "katze"), ("Pizza", "pizza"), ("eine Katze", "katze"), ("pizza on a plate", "pizza")] {
        let found = search(&mut a, query);
        assert_eq!(found.iter().filter(|w| *w == want).count(), 3, "{query}: {found:?}");
    }
    for (query, want) in [("Hund", "hund"), ("a dog", "hund"), ("Fahrrad", "fahrrad"), ("Berge", "berge")] {
        let found = search(&mut a, query);
        assert_eq!(found.first().map(String::as_str), Some(want), "{query}: {found:?}");
    }
    // Notes are another kind, and not approved here.
    let r = a.call("index.search", json!({ "query": "Katze", "mode": "keyword" })).unwrap();
    assert!(r["results"].as_array().unwrap().is_empty(), "{r}");

    // Tags, by keyword too.
    let cat = folder.join(r"katze\897b96f7eb5410d8.jpg");
    let t = a.call("photos.tags", json!({ "path": cat })).unwrap();
    println!("Schlagwörter: {}", t["tags"]);
    assert_eq!(t["state"], "ready");
    assert!(t["width"].as_u64().unwrap() > 0 && t["height"].as_u64().unwrap() > 0);
    assert!(t["tags"].as_array().unwrap().iter().any(|x| x["id"] == "cat"), "{t}");
    let r = a.call("index.search", json!({ "query": "Katze", "kind": "photo", "mode": "keyword" })).unwrap();
    assert!(result_paths(&r).iter().any(|p| p.starts_with("katze/")), "{r}");

    // Similar photos: the other cats first.
    let r = a.call("photos.similar", json!({ "path": cat, "k": 2 })).unwrap();
    let found = result_paths(&r);
    assert!(found.iter().all(|p| p.starts_with("katze/") && !p.contains("897b96f7eb5410d8")), "{r}");
    assert_eq!(rpc_code(a.call("photos.tags", json!({ "path": folder.join("notiz.md") }))), code::NOT_FOUND);
    let mut b = app(&setup, "app-b");
    assert_eq!(rpc_code(b.call("photos.similar", json!({ "path": cat }))), code::NOT_APPROVED);

    // A deleted photo leaves the results at once and the index with the next sync.
    files::delete_file(&cat).unwrap();
    let found = search(&mut a, "Katze");
    assert_eq!(found.iter().filter(|w| *w == "katze").count(), 2, "{found:?}");
    a.call("index.sync", json!({ "index": id })).unwrap();
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let s = a.call("index.status", json!({ "index": id })).unwrap();
        if s["state"] == "ready" && s["photos"]["photos"] == PHOTOS.len() - 1 {
            break;
        }
        assert!(Instant::now() < until, "{s}");
        std::thread::sleep(Duration::from_millis(100));
    }
}
