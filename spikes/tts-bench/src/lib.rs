//! TTS spike: which local text-to-speech engine reads the assistant's answers
//! aloud in German and English, at what cost. See `RESULTS.md`.

pub mod audio;
pub mod engine;
pub mod espeak;
pub mod kitten;
pub mod lexicon;
pub mod markdown;
pub mod mos;
pub mod normalize;
pub mod ortrt;
pub mod parakeet;
pub mod piper;
pub mod segment;
pub mod sys;
pub mod wer;
pub mod winrt;

use std::path::PathBuf;

/// Models, samples and outputs live in the main checkout so they survive the
/// removal of a worktree; `TTS_BENCH_DATA` points there, otherwise the
/// crate folder is used.
pub fn data_dir() -> PathBuf {
    match std::env::var("TTS_BENCH_DATA") {
        Ok(p) => PathBuf::from(p),
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    }
}

pub fn models_dir() -> PathBuf {
    data_dir().join("models")
}

/// Test texts are part of the code (small, written for this spike).
pub fn texts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("texts")
}
