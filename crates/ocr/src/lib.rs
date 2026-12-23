//! Swappable OCR engines; PaddleOCR PP-OCRv5 on ONNX Runtime by default.
//!
//! The Circle to Search worker uses it in stages through [`OcrSession`]:
//! detect all text lines of the frozen frame first (fast, so the overlay can
//! show text regions), recognize the lines under the user's selection next,
//! and the rest in the background. Results stream back as events.
//!
//! ```no_run
//! use std::sync::Arc;
//! use pilotlight_ocr::{Frame, OcrEngine, OcrEvent, OcrSession, PaddleConfig, PaddleOcr, Rect, SessionOptions};
//!
//! # fn demo(pixels: Vec<u8>, w: u32, h: u32, ort: &std::path::Path, models: &std::path::Path) -> Result<(), pilotlight_ocr::OcrError> {
//! let cfg = PaddleConfig::from_models_dir(ort, models);
//! let session = OcrSession::start(
//!     move || Ok(Box::new(PaddleOcr::new(&cfg)?) as Box<dyn OcrEngine>),
//!     SessionOptions::default(),
//!     None,
//! );
//! session.detect(Frame::new(Arc::new(pixels), w, h, w as usize * 4, pilotlight_ocr::PixelFormat::Bgra8)?.with_dpi_scale(1.5));
//! let region = session.recognize_region(Rect::new(100.0, 200.0, 600.0, 150.0));
//! while let Ok(event) = session.events().recv() {
//!     match event {
//!         OcrEvent::Detected { boxes, .. } => { /* show line boxes */ }
//!         OcrEvent::Lines(lines) => { /* words become selectable */ }
//!         OcrEvent::RegionDone(id) if id == region => { /* selection fully readable */ }
//!         OcrEvent::Finished { .. } | OcrEvent::Failed(_) => break,
//!         _ => {}
//!     }
//! }
//! # Ok(()) }
//! ```

mod cancel;
mod det;
mod dict;
mod engine;
mod error;
mod geom;
mod imgops;
mod paddle;
pub mod power;
mod queue;
mod rec;
mod session;

pub use cancel::CancelToken;
pub use det::DetParams;
pub use dict::Charset;
pub use engine::{
    Frame, ImageView, LineBox, LineResult, OcrEngine, PixelFormat, Point, Quad, Rect, TextLine, Word, quad_center,
};
pub use error::OcrError;
pub use paddle::{Arena, PaddleConfig, PaddleOcr, RuntimeOptions};
pub use queue::WorkQueue;
pub use rec::RecParams;
pub use session::{OcrEvent, OcrSession, RegionId, SessionOptions, Waker};

/// The `ort` version this crate is built against, for callers that need to
/// share one ONNX Runtime environment (see [`PaddleOcr::with_environment`]).
pub use ort;
