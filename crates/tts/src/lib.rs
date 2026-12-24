//! Read-aloud: a Markdown answer, possibly still streaming, becomes sentences
//! ([`segment`]), words a voice can read ([`normalize`]), audio ([`engine`]:
//! Windows' voices in [`onecore`], local Pocket TTS voices in [`pocket`]) and sound
//! ([`player`]), driven by a [`speaker::Speaker`].
//!
//! Measurements: Windows' voices in `spikes/tts-bench/RESULTS.md`, Pocket TTS in
//! `spikes/pocket-tts/RESULTS.md`.

mod com;
pub mod engine;
pub mod lang;
pub mod markdown;
pub mod normalize;
pub mod onecore;
pub mod player;
pub mod pocket;
pub mod render;
pub mod segment;
pub mod speaker;
pub mod stretch;

pub use engine::{Audio, Engine, EngineFactory, Gender, Prosody, TtsError, Voice};
pub use normalize::Lang;
pub use speaker::{Event, Reason, Request, Speaker};

/// A speaker with Windows' voices and the default output device.
pub fn speaker(events: impl Fn(Event) + Send + Sync + 'static) -> Result<Speaker, TtsError> {
    Speaker::new(
        Box::new(onecore::OneCore::boxed),
        player::Wasapi::factory(),
        events,
    )
}

/// A speaker with Windows' voices that plays into nothing, in real time
/// (measurements; nothing is heard).
pub fn silent_speaker(events: impl Fn(Event) + Send + Sync + 'static) -> Result<Speaker, TtsError> {
    let sink = player::NullSink::realtime();
    Speaker::new(
        Box::new(onecore::OneCore::boxed),
        Box::new(move || Box::new(sink)),
        events,
    )
}

/// All voices: the installed Pocket TTS voices first (the default voice comes from
/// them), then Windows' voices. Only the runtime uses it: the local voices load
/// ONNX Runtime and some 300 MB, which its speech output module unloads after idle.
#[cfg(feature = "pocket")]
pub fn all_engines() -> Result<Box<dyn Engine>, TtsError> {
    let models = emberwick_core::paths::models_dir();
    let ort = emberwick_core::paths::ort_dll();
    let mut engines = Vec::new();
    if !pocket::voices(&models).is_empty() {
        if emberwick_core::files::is_file(&ort) {
            engines.push(pocket::Pocket::boxed(&models, &ort));
        } else {
            emberwick_core::warn!("Vorlesen: ONNX Runtime fehlt, nur Windows-Stimmen");
        }
    }
    match onecore::OneCore::boxed() {
        Ok(e) => engines.push(e),
        Err(e) if !engines.is_empty() => {
            emberwick_core::warn!("Vorlesen: Windows-Stimmen nicht verfügbar: {e}");
        }
        Err(e) => return Err(e),
    }
    Ok(Box::new(engine::Multi::new(engines)))
}

/// A speaker with [`all_engines`]; `silent` plays into nothing in real time.
#[cfg(feature = "pocket")]
pub fn all_voices_speaker(
    silent: bool,
    events: impl Fn(Event) + Send + Sync + 'static,
) -> Result<Speaker, TtsError> {
    let sink: player::SinkFactory = if silent {
        let sink = player::NullSink::realtime();
        Box::new(move || Box::new(sink))
    } else {
        player::Wasapi::factory()
    };
    Speaker::new(Box::new(all_engines), sink, events)
}

/// The installed voices of all engines, without loading a model (Windows' voices and
/// the Pocket TTS packages in the models folder).
pub fn voices() -> Result<Vec<Voice>, TtsError> {
    let mut all = pocket::voices(&emberwick_core::paths::models_dir());
    all.extend(onecore::voices()?);
    Ok(all)
}

/// The voice for `lang` when the user chose none: Pocket TTS George if installed, else
/// Windows' default.
pub fn default_voice(lang: Lang) -> Result<Option<Voice>, TtsError> {
    let local = pocket::voices(&emberwick_core::paths::models_dir())
        .into_iter()
        .find(|v| v.lang() == Some(lang));
    match local {
        Some(v) => Ok(Some(v)),
        None => onecore::default_voice(lang),
    }
}
