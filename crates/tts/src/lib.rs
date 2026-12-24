//! Read-aloud: a Markdown answer, possibly still streaming, becomes sentences
//! ([`segment`]), words a voice can read ([`normalize`]), audio ([`engine`],
//! [`onecore`]) and sound ([`player`]), driven by a [`speaker::Speaker`].
//!
//! Measurements and the choice of Windows' own voices are in
//! `spikes/tts-bench/RESULTS.md`.

mod com;
pub mod engine;
pub mod lang;
pub mod markdown;
pub mod normalize;
pub mod onecore;
pub mod player;
pub mod render;
pub mod segment;
pub mod speaker;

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
