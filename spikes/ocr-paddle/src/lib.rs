//! PaddleOCR PP-OCRv5 pipeline for the Circle-to-Search overlay (spike).
//!
//! Reusable engine code: `engine` (types + trait), `paddle` (ORT sessions),
//! `det`, `rec`, `dict`, `geom`, `imgops`. None of these depend on the `image`
//! crate; callers hand in a borrowed BGRA/RGB buffer.
//!
//! Spike-only tooling: `eval` (CER and word-box metrics), `synth` (scan
//! simulation), `mem` (process memory counters).

pub mod det;
pub mod dict;
pub mod engine;
pub mod eval;
pub mod geom;
pub mod imgops;
pub mod mem;
pub mod paddle;
pub mod power;
pub mod rec;
pub mod synth;

pub use engine::{ImageView, OcrEngine, PixelFormat, Point, Quad, TextLine, Word};
pub use paddle::{Arena, PaddleConfig, PaddleOcr, RuntimeOptions, Timings};
