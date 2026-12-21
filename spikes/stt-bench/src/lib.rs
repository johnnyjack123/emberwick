//! Local speech-to-text building blocks for the assistant pill.
//!
//! `engine` (trait), `vad` (Silero), `dictation` (VAD + ASR loop) and the
//! engine implementations are meant to move into the app largely unchanged;
//! `textnorm` and `mem` exist for benchmarking.

pub mod audio;
pub mod dictation;
pub mod engine;
pub mod mem;
pub mod ortrt;
pub mod parakeet;
pub mod textnorm;
pub mod vad;
#[cfg(feature = "whisper")]
pub mod whisper;

pub use engine::{SpeechEngine, Transcript, SAMPLE_RATE};
