//! End to end with the real models: one test function, because ONNX Runtime
//! allows one environment per process and the engine is heavy.

mod common;

use std::sync::Arc;
use std::time::Duration;

use pilotlight_core::test_assets::{self, OCR_MODELS, ORT};
use pilotlight_ocr::{Frame, ImageView, OcrEngine, OcrEvent, OcrSession, PaddleOcr, PixelFormat, Rect, SessionOptions};

const LINES: [&str; 4] =
    ["Größe: 42 cm, Gewicht 1,5 kg", "Äpfel und Birnen für Müller", "Übermäßig schöne Straße", "Öl, Ärger, Übung und Füße"];

const UMLAUT_WORDS: [&str; 11] =
    ["Größe", "Äpfel", "für", "Müller", "Übermäßig", "schöne", "Straße", "Öl", "Ärger", "Übung", "Füße"];

#[test]
fn reads_german_text_with_umlauts() {
    let cfg = common::paddle_paths();
    let needs = [
        (ORT, cfg.ort_dylib.as_path()),
        (OCR_MODELS, &cfg.det_model),
        (OCR_MODELS, &cfg.rec_model),
        (OCR_MODELS, &cfg.rec_dict),
    ];
    if !test_assets::available(&needs) {
        return;
    }
    // 22 px Segoe UI is regular UI text at 150 % scaling.
    let (pixels, w, h, tops) = common::render_text(&LINES, 22);
    let stride = w as usize * 4;
    let mut engine = PaddleOcr::new(&cfg).expect("engine");
    assert!(engine.uses_shared_arena());

    let view = ImageView::bgra(&pixels, w, h, stride).unwrap().with_dpi_scale(1.5);
    let lines = engine.read_all(&view).expect("read_all");
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, LINES, "reading order and exact text");
    let words: Vec<&str> = lines.iter().flat_map(|l| l.words.iter().map(|w| w.text.as_str())).collect();
    for want in UMLAUT_WORDS {
        assert!(words.iter().any(|w| w.trim_end_matches([',', ':']) == want), "missing {want:?} in {words:?}");
    }
    for line in &lines {
        for word in &line.words {
            let (x0, x1) = (word.quad[0].x, word.quad[1].x);
            assert!(x0 < x1 && x0 >= 0.0 && x1 <= w as f32, "{:?} box {:?}", word.text, word.quad);
        }
    }

    // Staged: the third line is requested before detection, so it must be
    // complete when its RegionDone arrives.
    let frame = Frame::new(Arc::new(pixels), w, h, stride, PixelFormat::Bgra8).unwrap().with_dpi_scale(1.5);
    let session = OcrSession::start(move || Ok(Box::new(engine) as Box<dyn OcrEngine>), SessionOptions::default(), None);
    let region = session.recognize_region(Rect::new(30.0, tops[2] as f32 + 8.0, 100.0, 4.0));
    session.detect(frame);
    let mut boxes = None;
    let mut read = vec![None; LINES.len()];
    let mut region_seen = false;
    loop {
        match session.events().recv_timeout(Duration::from_secs(20)).expect("event") {
            OcrEvent::Ready { .. } => {}
            OcrEvent::Detected { boxes: b, .. } => {
                assert_eq!(b.len(), LINES.len());
                boxes = Some(b);
            }
            OcrEvent::Lines(results) => {
                for r in results {
                    read[r.index] = r.line.map(|l| l.text);
                }
            }
            OcrEvent::RegionDone(id) => {
                assert_eq!(id, region);
                assert_eq!(read[2].as_deref(), Some(LINES[2]));
                region_seen = true;
            }
            OcrEvent::Finished { .. } => break,
            OcrEvent::Failed(e) => panic!("{e}"),
        }
    }
    assert!(boxes.is_some() && region_seen);
    let read: Vec<&str> = read.iter().map(|t| t.as_deref().unwrap_or("")).collect();
    assert_eq!(read, LINES);
}
