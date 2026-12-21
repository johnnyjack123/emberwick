//! Local speech recognition for the assistant pill: voice activity
//! detection (Silero) and swappable recognition engines (Parakeet,
//! optionally Whisper).
//!
//! Everything here lives in the short-lived assist process. Models are
//! loaded when dictation starts and dropped when it ends.

pub mod engine;
pub mod error;
pub mod ort_env;
pub mod parakeet;
pub mod paths;
pub mod vad;
#[cfg(feature = "whisper")]
pub mod whisper;

pub use engine::{EngineChoice, EngineKind, SAMPLE_RATE, SpeechEngine, Transcript};
pub use error::{SpeechError, SpeechWarning};
pub use ort_env::OrtRuntime;
pub use paths::ModelPaths;
