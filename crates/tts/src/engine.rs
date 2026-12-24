//! What every voice engine offers: the installed voices, a default per
//! language, and text -> audio. Windows' own voices ([`crate::onecore`]) are
//! the first engine; a local model (Kitten TTS) can be added behind the same trait.

use std::fmt;

use emberwick_core::tr;

use crate::normalize::Lang;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gender {
    Female,
    Male,
    Unknown,
}

impl Gender {
    pub fn as_str(self) -> &'static str {
        match self {
            Gender::Female => "female",
            Gender::Male => "male",
            Gender::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Voice {
    /// Stable id across sessions and machines, `<engine>:<language>:<name>`
    /// ("onecore:de-DE:Katja"); the settings store it.
    pub id: String,
    pub engine: &'static str,
    /// BCP 47 tag ("de-DE").
    pub language: String,
    /// Short name ("Katja").
    pub name: String,
    pub gender: Gender,
}

impl Voice {
    pub fn lang(&self) -> Option<Lang> {
        Lang::from_code(&self.language)
    }
}

/// How fast and how loud.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prosody {
    /// 1.0 is the voice's normal speed; 0.5 to 2.0 is sensible.
    pub rate: f32,
    /// 0.0 to 1.0 of the voice's full volume (the system volume still applies).
    pub volume: f32,
}

impl Default for Prosody {
    fn default() -> Self {
        Self {
            rate: 1.0,
            volume: 1.0,
        }
    }
}

impl Prosody {
    pub const MIN_RATE: f32 = 0.5;
    pub const MAX_RATE: f32 = 2.0;

    pub fn clamped(self) -> Self {
        Self {
            rate: self.rate.clamp(Self::MIN_RATE, Self::MAX_RATE),
            volume: self.volume.clamp(0.0, 1.0),
        }
    }
}

/// Mono 16-bit PCM.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Audio {
    pub samples: Vec<i16>,
    pub rate: u32,
}

impl Audio {
    pub fn duration_ms(&self) -> u64 {
        if self.rate == 0 {
            return 0;
        }
        self.samples.len() as u64 * 1000 / self.rate as u64
    }

    /// Appends `ms` of silence (the pause between sentences).
    pub fn pad(&mut self, ms: u32) {
        let n = self.rate as usize * ms as usize / 1000;
        self.samples.resize(self.samples.len() + n, 0);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TtsError {
    /// No voice installed for the language (or the voice id is unknown).
    NoVoice(String),
    /// The engine failed.
    Engine(String),
    /// The sound output failed.
    Output(String),
}

impl fmt::Display for TtsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TtsError::NoVoice(what) => f.write_str(&tr!(
                "Keine Stimme für {what} installiert",
                "No voice installed for {what}",
                what = what
            )),
            TtsError::Engine(e) => f.write_str(&tr!(
                "Die Sprachausgabe ist fehlgeschlagen: {e}",
                "Speech output failed: {e}",
                e = e
            )),
            TtsError::Output(e) => f.write_str(&tr!(
                "Die Tonausgabe ist fehlgeschlagen: {e}",
                "Sound output failed: {e}",
                e = e
            )),
        }
    }
}

impl std::error::Error for TtsError {}

impl From<windows::core::Error> for TtsError {
    fn from(e: windows::core::Error) -> Self {
        TtsError::Engine(format!("{:#010x}: {}", e.code().0, e.message().trim()))
    }
}

pub trait Engine {
    /// Installed voices.
    fn voices(&self) -> Vec<Voice>;

    /// The voice for `lang` when the user chose none, or one that is gone.
    fn default_voice(&self, lang: Lang) -> Option<Voice>;

    /// Speaks plain text (already normalised) with the voice `voice_id`.
    fn synthesize(
        &mut self,
        text: &str,
        voice_id: &str,
        prosody: Prosody,
    ) -> Result<Audio, TtsError>;

    /// The voice to use: `wanted` if it is installed and speaks `lang`, else the default.
    fn pick(&self, lang: Lang, wanted: Option<&str>) -> Result<Voice, TtsError> {
        if let Some(id) = wanted.filter(|w| !w.is_empty())
            && let Some(v) = self
                .voices()
                .into_iter()
                .find(|v| v.id.eq_ignore_ascii_case(id) && v.lang() == Some(lang))
        {
            return Ok(v);
        }
        self.default_voice(lang).ok_or_else(|| {
            TtsError::NoVoice(
                match lang {
                    Lang::De => tr!("Deutsch", "German"),
                    Lang::En => tr!("Englisch", "English"),
                }
                .into(),
            )
        })
    }
}

/// Builds an engine on the thread that will use it (WinRT objects and future
/// ONNX sessions stay on one thread).
pub type EngineFactory = Box<dyn Fn() -> Result<Box<dyn Engine>, TtsError> + Send + Sync>;

#[cfg(test)]
pub(crate) mod fake {
    //! An engine without sound for tests: one sample per character.

    use super::*;

    pub struct FakeEngine {
        pub spoken: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// Delay per call, to imitate a slow engine.
        pub delay_ms: u64,
    }

    pub fn voice(lang: &str, name: &str) -> Voice {
        Voice {
            id: format!("fake:{lang}:{name}"),
            engine: "fake",
            language: lang.into(),
            name: name.into(),
            gender: Gender::Unknown,
        }
    }

    impl Engine for FakeEngine {
        fn voices(&self) -> Vec<Voice> {
            vec![
                voice("de-DE", "Anna"),
                voice("de-DE", "Bernd"),
                voice("en-US", "Cleo"),
            ]
        }

        fn default_voice(&self, lang: Lang) -> Option<Voice> {
            self.voices().into_iter().find(|v| v.lang() == Some(lang))
        }

        fn synthesize(
            &mut self,
            text: &str,
            voice_id: &str,
            _: Prosody,
        ) -> Result<Audio, TtsError> {
            if self.delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.delay_ms));
            }
            self.spoken
                .lock()
                .unwrap()
                .push(format!("{voice_id}|{text}"));
            Ok(Audio {
                samples: vec![1; text.chars().count()],
                rate: 1000,
            })
        }
    }

    #[test]
    fn pick_falls_back_to_the_default() {
        let e = FakeEngine {
            spoken: Default::default(),
            delay_ms: 0,
        };
        assert_eq!(
            e.pick(Lang::De, Some("fake:de-DE:Bernd")).unwrap().name,
            "Bernd"
        );
        assert_eq!(
            e.pick(Lang::De, Some("FAKE:DE-DE:BERND")).unwrap().name,
            "Bernd"
        );
        assert_eq!(
            e.pick(Lang::De, Some("fake:en-US:Cleo")).unwrap().name,
            "Anna",
            "wrong language"
        );
        assert_eq!(e.pick(Lang::En, Some("gone")).unwrap().name, "Cleo");
        assert_eq!(e.pick(Lang::En, None).unwrap().name, "Cleo");
    }
}
