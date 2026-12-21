//! Engine-agnostic speech-to-text interface.
//!
//! The assistant process only ever talks to `dyn SpeechEngine`, so Whisper and
//! Parakeet (or anything later) can be swapped by configuration without
//! touching the dictation loop or the UI.

use anyhow::Result;

/// Audio contract for every engine: 16 kHz, mono, f32 in [-1, 1].
/// Capture resamples once (WASAPI) so engines never deal with formats.
pub const SAMPLE_RATE: usize = 16_000;

#[derive(Debug, Clone, Default)]
pub struct Transcript {
    pub text: String,
}

pub trait SpeechEngine {
    /// Short identifier for logs and result tables, e.g. "whisper/small-q8_0".
    fn name(&self) -> String;

    /// Accurate transcription of a complete utterance.
    fn transcribe(&mut self, pcm_16k_mono: &[f32]) -> Result<Transcript>;

    /// Transcription of a still-growing utterance for the live preview.
    /// Engines may trade accuracy for speed here because the result is
    /// replaced by [`SpeechEngine::transcribe`] once the user stops talking.
    fn transcribe_partial(&mut self, pcm_16k_mono: &[f32]) -> Result<Transcript> {
        self.transcribe(pcm_16k_mono)
    }
}
