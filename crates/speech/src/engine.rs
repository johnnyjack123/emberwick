//! Engine-agnostic speech-to-text interface and runtime engine selection.
//!
//! The dictation controller only ever talks to `dyn SpeechEngine`, so Parakeet
//! and Whisper (or anything later) are swapped by configuration without
//! touching the dictation loop or the UI.

use std::fmt;
use std::path::PathBuf;

use crate::error::SpeechError;
use crate::ort_env::OrtRuntime;
use crate::paths::ModelPaths;

/// Audio contract for every engine: 16 kHz, mono, f32 in [-1, 1].
/// Capture resamples once, so engines never deal with formats.
pub const SAMPLE_RATE: usize = 16_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
}

pub trait SpeechEngine: Send {
    /// Short identifier for logs, e.g. "whisper/small-q8_0".
    fn name(&self) -> String;

    /// Accurate transcription of a complete utterance.
    fn transcribe(&mut self, pcm_16k_mono: &[f32]) -> Result<Transcript, SpeechError>;

    /// Transcription of a still-growing utterance for the live preview.
    /// Engines may trade accuracy for speed here because the result is
    /// replaced by [`SpeechEngine::transcribe`] once the segment closes.
    fn transcribe_partial(&mut self, pcm_16k_mono: &[f32]) -> Result<Transcript, SpeechError> {
        self.transcribe(pcm_16k_mono)
    }
}

/// The engines the settings can choose from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngineKind {
    Parakeet,
    Whisper,
}

impl EngineKind {
    pub const ALL: [EngineKind; 2] = [EngineKind::Parakeet, EngineKind::Whisper];

    /// Stable id for the settings file.
    pub fn id(self) -> &'static str {
        match self {
            Self::Parakeet => "parakeet",
            Self::Whisper => "whisper",
        }
    }

    pub fn from_id(id: &str) -> Result<Self, SpeechError> {
        Self::ALL
            .into_iter()
            .find(|k| k.id().eq_ignore_ascii_case(id.trim()))
            .ok_or_else(|| SpeechError::UnknownEngine(id.to_string()))
    }

    /// Name for the settings UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::Parakeet => {
                "Parakeet TDT 0.6B v3 – genau und schnell, ca. 0,8 GB RAM beim Diktieren"
            }
            Self::Whisper => {
                "Whisper small – sparsamer (ca. 0,45 GB RAM), aber ungenauer und langsamer"
            }
        }
    }

    /// Whisper is an opt-in cargo feature (it needs clang to build).
    pub fn is_available(self) -> bool {
        match self {
            Self::Parakeet => true,
            Self::Whisper => cfg!(feature = "whisper"),
        }
    }
}

/// The settings as this build follows them: without Whisper, dictation and the runtime
/// fall back to Parakeet, so its models are the ones that count and Whisper is not
/// offered.
pub fn effective_config(cfg: &emberwick_core::config::Config) -> emberwick_core::config::Config {
    let mut cfg = cfg.clone();
    if !EngineKind::Whisper.is_available() {
        cfg.speech.engine = emberwick_core::config::SpeechEngineKind::Parakeet;
    }
    cfg
}

impl fmt::Display for EngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

pub type EngineLoader = Box<dyn FnOnce() -> Result<Box<dyn SpeechEngine>, SpeechError> + Send>;

/// Which engine to load, with its files and thread count.
pub enum EngineChoice {
    /// Model folder with `nemo128.onnx`, `encoder-model.int8.onnx`,
    /// `decoder_joint-model.int8.onnx` and `vocab.txt`.
    Parakeet { model_dir: PathBuf, threads: usize },
    /// A ggml model file, e.g. `ggml-small-q8_0.bin`; `language` is the spoken language
    /// (ISO code), `None` to detect it.
    Whisper {
        model: PathBuf,
        threads: usize,
        language: Option<String>,
    },
    /// Anything else, e.g. a test double.
    Custom { name: String, load: EngineLoader },
}

impl EngineChoice {
    /// Recommended settings per engine (from the stt-bench spike): Parakeet
    /// is as fast with 4 threads as with 8; Whisper gains 35-40 % from 8.
    pub fn recommended(kind: EngineKind, models: &ModelPaths) -> Self {
        match kind {
            EngineKind::Parakeet => Self::Parakeet {
                model_dir: models.parakeet_dir(),
                threads: 4,
            },
            EngineKind::Whisper => Self::Whisper {
                model: models.whisper_model("small-q8_0"),
                threads: 8,
                language: None,
            },
        }
    }

    /// The spoken language (`speech.language`, empty = detect). Only Whisper takes it:
    /// Parakeet always detects the language by itself.
    pub fn with_language(mut self, code: &str) -> Self {
        if let Self::Whisper { language, .. } = &mut self {
            let code = code.trim();
            *language = (!code.is_empty()).then(|| code.to_ascii_lowercase());
        }
        self
    }

    pub fn kind(&self) -> Option<EngineKind> {
        match self {
            Self::Parakeet { .. } => Some(EngineKind::Parakeet),
            Self::Whisper { .. } => Some(EngineKind::Whisper),
            Self::Custom { .. } => None,
        }
    }

    /// Cheap up-front check so a missing download is reported before the
    /// microphone opens.
    pub fn check(&self) -> Result<(), SpeechError> {
        match self {
            Self::Parakeet { model_dir, .. } => {
                crate::parakeet::ParakeetEngine::check_files(model_dir)
            }
            Self::Whisper { model, .. } => {
                if !cfg!(feature = "whisper") {
                    return Err(SpeechError::EngineUnavailable("Whisper"));
                }
                crate::ort_env::check_model(model)
            }
            Self::Custom { .. } => Ok(()),
        }
    }

    pub fn load(self, ort: &OrtRuntime) -> Result<Box<dyn SpeechEngine>, SpeechError> {
        match self {
            Self::Parakeet { model_dir, threads } => {
                let env = ort.environment()?;
                Ok(Box::new(crate::parakeet::ParakeetEngine::load(
                    &env, &model_dir, threads,
                )?))
            }
            #[cfg(feature = "whisper")]
            Self::Whisper {
                model,
                threads,
                language,
            } => {
                let mut engine = crate::whisper::WhisperEngine::load(&model, threads)?;
                engine.set_language(language.as_deref());
                Ok(Box::new(engine))
            }
            #[cfg(not(feature = "whisper"))]
            Self::Whisper { .. } => Err(SpeechError::EngineUnavailable("Whisper")),
            Self::Custom { load, .. } => load(),
        }
    }
}

impl fmt::Debug for EngineChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parakeet { model_dir, threads } => f
                .debug_struct("Parakeet")
                .field("model_dir", model_dir)
                .field("threads", threads)
                .finish(),
            Self::Whisper {
                model,
                threads,
                language,
            } => f
                .debug_struct("Whisper")
                .field("model", model)
                .field("threads", threads)
                .field("language", language)
                .finish(),
            Self::Custom { name, .. } => f
                .debug_struct("Custom")
                .field("name", name)
                .finish_non_exhaustive(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_ids_round_trip() {
        for kind in EngineKind::ALL {
            assert_eq!(EngineKind::from_id(kind.id()).unwrap(), kind);
        }
        assert_eq!(
            EngineKind::from_id(" Whisper ").unwrap(),
            EngineKind::Whisper
        );
        assert!(matches!(
            EngineKind::from_id("vosk"),
            Err(SpeechError::UnknownEngine(_))
        ));
    }

    #[test]
    fn whisper_availability_follows_feature() {
        assert!(EngineKind::Parakeet.is_available());
        assert_eq!(
            EngineKind::Whisper.is_available(),
            cfg!(feature = "whisper")
        );
        let mut cfg = emberwick_core::config::Config::default();
        cfg.speech.engine = emberwick_core::config::SpeechEngineKind::Whisper;
        let wanted = if cfg!(feature = "whisper") {
            emberwick_core::config::SpeechEngineKind::Whisper
        } else {
            emberwick_core::config::SpeechEngineKind::Parakeet
        };
        assert_eq!(effective_config(&cfg).speech.engine, wanted);
    }

    #[test]
    fn only_whisper_takes_the_spoken_language() {
        let models = ModelPaths::new(PathBuf::from(r"C:\m"));
        let lang = |c: EngineChoice| match c {
            EngineChoice::Whisper { language, .. } => language,
            _ => Some("-".into()),
        };
        let whisper = || EngineChoice::recommended(EngineKind::Whisper, &models);
        assert_eq!(lang(whisper().with_language(" EN ")), Some("en".into()));
        assert_eq!(lang(whisper().with_language("")), None, "empty = detect");
        let parakeet = EngineChoice::recommended(EngineKind::Parakeet, &models).with_language("en");
        assert!(matches!(parakeet, EngineChoice::Parakeet { .. }));
    }
}
