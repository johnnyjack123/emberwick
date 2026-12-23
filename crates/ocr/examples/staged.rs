//! Staged OCR of an image file, timed like the screen search worker.
//!
//! ```text
//! cargo run --release -p pilotlight-ocr --example staged -- <image.png> [--rect x,y,w,h] [--dpi 1.5] [--print]
//! ```
//!
//! Model and ONNX Runtime paths come from `PILOTLIGHT_MODELS_DIR` / `PILOTLIGHT_ORT_DLL`
//! or the main checkout.

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::Arc;
use std::time::Instant;

use pilotlight_ocr::{Frame, OcrEngine, OcrEvent, OcrSession, PaddleOcr, PixelFormat, Rect, SessionOptions};

fn main() {
    let t0 = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    let Some(path) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("Aufruf: staged <bild.png> [--rect x,y,w,h] [--dpi 1.5] [--print]");
        std::process::exit(2);
    };
    let Some(cfg) = common::paddle_config() else {
        eprintln!("Modelle oder onnxruntime.dll nicht gefunden (PILOTLIGHT_MODELS_DIR / PILOTLIGHT_ORT_DLL setzen).");
        std::process::exit(1);
    };
    let rect = opt("--rect").map(|r| {
        let v: Vec<f32> = r.split(',').map(|x| x.trim().parse().expect("--rect x,y,w,h")).collect();
        Rect::new(v[0], v[1], v[2], v[3])
    });
    let dpi: f32 = opt("--dpi").map_or(1.0, |d| d.parse().expect("--dpi"));
    let print = args.iter().any(|a| a == "--print");

    // Decoding is not part of the worker's timeline (it gets a capture), so
    // the clock starts after it.
    let img = image::open(path).expect("Bild lesen").to_rgb8();
    let (w, h) = img.dimensions();
    let frame = Frame::new(Arc::new(img.into_raw()), w, h, w as usize * 3, PixelFormat::Rgb8).unwrap().with_dpi_scale(dpi);
    println!("Bild {w}×{h}, DPI-Skalierung {dpi}, dekodiert nach {} ms", t0.elapsed().as_millis());

    pilotlight_ocr::power::opt_out_of_power_throttling();
    let t0 = Instant::now();
    let ms = || t0.elapsed().as_secs_f64() * 1e3;
    let session =
        OcrSession::start(move || Ok(Box::new(PaddleOcr::new(&cfg)?) as Box<dyn OcrEngine>), SessionOptions::default(), None);
    let region = rect.map(|r| session.recognize_region(r));
    session.detect(frame);
    let mut lines = Vec::new();
    while let Ok(event) = session.events().recv() {
        match event {
            OcrEvent::Ready { load } => println!("{:7.0} ms  geladen ({} ms)", ms(), load.as_millis()),
            OcrEvent::Detected { boxes, elapsed } => {
                println!("{:7.0} ms  {} Zeilen erkannt (Detektion {} ms)", ms(), boxes.len(), elapsed.as_millis())
            }
            OcrEvent::Lines(batch) => lines.extend(batch.into_iter().filter_map(|r| r.line.map(|l| (r.index, l)))),
            OcrEvent::RegionDone(id) if Some(id) == region => println!("{:7.0} ms  Auswahl lesbar", ms()),
            OcrEvent::RegionDone(_) => {}
            OcrEvent::Finished { elapsed } => {
                println!("{:7.0} ms  alles gelesen: {} Textzeilen (Erkennung {} ms)", ms(), lines.len(), elapsed.as_millis());
                break;
            }
            OcrEvent::Failed(e) => {
                eprintln!("Fehler: {e}");
                std::process::exit(1);
            }
        }
    }
    println!("RAM: {}", memory());
    // The session frees the engine right after `Finished`; this is what the
    // overlay process holds while the user keeps selecting text.
    std::thread::sleep(std::time::Duration::from_millis(300));
    println!("RAM nach Freigabe der Engine: {}", memory());
    if print {
        lines.sort_by_key(|(i, _)| *i);
        for (_, l) in &lines {
            println!("{:5.3}  {}", l.confidence, l.text);
        }
    }
}

fn memory() -> String {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: `c` is a correctly sized counters struct; the pseudo-handle is always valid.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb) };
    if ok.is_err() {
        return "unbekannt".into();
    }
    let mib = |v: usize| v as f64 / (1024.0 * 1024.0);
    format!(
        "privat {:.0} MiB (Spitze {:.0} MiB), Working Set {:.0} MiB (Spitze {:.0} MiB)",
        mib(c.PrivateUsage),
        mib(c.PeakPagefileUsage),
        mib(c.WorkingSetSize),
        mib(c.PeakWorkingSetSize)
    )
}
