//! End-to-end tests of the local AI runtime: `pilotlight-runtime.exe` on pipe names of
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

use pilotlight_core::test_assets;
use pilotlight_runtime_client::protocol::{base64, code};
use pilotlight_runtime_client::{Client, Error};

static NEXT: AtomicU32 = AtomicU32::new(0);

/// Messages are checked in German; without this the runtime would follow the
/// Windows display language, which is English on CI runners.
const GERMAN: &str = "[general]\nlanguage = \"de\"\n";

/// The source checkout with `spikes/` and `third_party/`: this one, or the main
/// checkout when running in a git worktree (`<main>\.claude\worktrees\<name>`).
fn checkout_with(sub: &str) -> Option<PathBuf> {
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let mut candidates = vec![here.clone()];
    let text = here.canonicalize().ok()?.to_string_lossy().into_owned();
    let text = text.trim_start_matches(r"\\?\");
    candidates[0] = PathBuf::from(text);
    if let Some(i) = text.find(r"\.claude\worktrees\") {
        candidates.push(PathBuf::from(&text[..i]));
    }
    candidates.into_iter().find(|c| c.join(sub).exists())
}

fn testdata(rel: &str) -> Option<PathBuf> {
    checkout_with(rel).map(|root| root.join(rel))
}

fn models_dir() -> PathBuf {
    std::env::var_os("PILOTLIGHT_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join(r"Pilotlight\models")
        })
}

fn ort_dll() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PILOTLIGHT_ORT_DLL").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let rel = r"third_party\onnxruntime-win-arm64-1.32.0\lib\onnxruntime.dll";
    checkout_with(rel).map(|root| root.join(rel))
}

/// A pipe name, config and data folder of its own; runtimes for it are started
/// the way the client library does it (on demand) and killed on drop.
struct Setup {
    pipe: String,
    dir: PathBuf,
    grace_ms: u32,
    started: Mutex<Vec<Child>>,
}

impl Setup {
    fn new(config: &str) -> Setup {
        Self::with_grace(config, 1500)
    }

    fn with_grace(config: &str, grace_ms: u32) -> Setup {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let name = format!("Pilotlight.Test.{}.{n}", std::process::id());
        let dir = std::env::temp_dir().join(format!(
            "pilotlight-runtime-test-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(
            dir.join("config").join("config.toml"),
            format!("{GERMAN}{config}"),
        )
        .unwrap();
        Setup {
            pipe: format!(r"\\.\pipe\{name}"),
            dir,
            grace_ms,
            started: Mutex::new(Vec::new()),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pilotlight-runtime"));
        cmd.arg("--runtime")
            .env("PILOTLIGHT_RUNTIME_PIPE", &self.pipe)
            .env("PILOTLIGHT_CONFIG_DIR", self.dir.join("config"))
            .env("PILOTLIGHT_DATA_DIR", self.dir.join("data"))
            .env("PILOTLIGHT_MODELS_DIR", models_dir())
            .env("PILOTLIGHT_RUNTIME_GRACE_MS", self.grace_ms.to_string());
        if let Some(dll) = ort_dll() {
            cmd.env("PILOTLIGHT_ORT_DLL", dll);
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
        let _ = std::fs::remove_dir_all(&self.dir);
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
fn raw(setup: &Setup) -> std::fs::File {
    drop(setup.client());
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
    let png = base64::encode(&std::fs::read(&crop).unwrap());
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
    let pcm = pilotlight_speech::wav::load_16k_mono(&hedda1).unwrap();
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
    assert!(ocr["problem"].as_str().unwrap().contains("abgeschaltet"));
    assert_eq!(status["modules"]["stt"]["enabled"], true);

    let list = c.call("runtime.modules", json!({})).unwrap();
    let ids: Vec<&str> = list["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["ocr", "stt"]);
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
    std::fs::write(setup.dir.join("config").join("config.toml"), GERMAN).unwrap();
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
