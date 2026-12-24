//! Local speech recognition for the assistant pill: microphone capture
//! (WASAPI), voice activity detection (Silero) and swappable recognition
//! engines (Parakeet, optionally Whisper), tied together by [`Dictation`].
//!
//! Everything here lives in the short-lived assist process. Models are
//! loaded when dictation starts and dropped when it ends.

pub mod capture;
pub mod diag;
pub mod dictation;
pub mod engine;
pub mod error;
pub mod level;
pub mod ort_env;
pub mod parakeet;
pub mod paths;
pub mod resample;
pub mod vad;
pub mod wav;
#[cfg(feature = "whisper")]
pub mod whisper;

pub use capture::{CaptureConfig, DeviceRole, MicCapture, MicProcessing};
pub use dictation::{
    AudioInput, Dictation, DictationConfig, DictationEvent, DictationSettings, FinalTiming, Mode,
    Prefix, PrefixLink, RecordingTranscript, Segment, VadChoice, transcribe_recording,
};
pub use engine::{EngineChoice, EngineKind, SAMPLE_RATE, SpeechEngine, Transcript};
pub use error::{SpeechError, SpeechWarning};
pub use level::{Level, LevelMeter};
pub use ort_env::OrtRuntime;
pub use paths::ModelPaths;
