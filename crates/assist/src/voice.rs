//! Dictation for the pill and the history's reply field: one [`Voice`] per recording,
//! polled by the UI after `notify` fired. Recognition runs in the caller's process with
//! the settings of `speech.*`; the models load in parallel to the microphone and are
//! released when the dictation ends.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use emberwick_core::config::{Speech, SpeechEngineKind};
use emberwick_core::{info, warn};
use emberwick_speech::{
    AudioInput, Dictation, DictationConfig, DictationEvent, DictationSettings, EngineChoice,
    EngineKind, Mode, ModelPaths, OrtRuntime, PrefixLink, SpeechError,
};

/// Where the audio comes from.
pub enum Source {
    Microphone,
    /// Test audio (16 kHz mono), never the user's voice.
    Samples {
        pcm: Vec<f32>,
        realtime: bool,
    },
}

impl Source {
    /// Loads a WAV and appends silence, so the recogniser's pause detection
    /// ends the session the way it does after real speech.
    pub fn wav(path: &Path, realtime: bool) -> Result<Source, String> {
        let mut pcm = emberwick_speech::wav::load_16k_mono(path).map_err(|e| e.to_string())?;
        let mut seed = 0x5eed;
        pcm.extend(emberwick_speech::wav::comfort_noise(
            emberwick_speech::SAMPLE_RATE * 3,
            &mut seed,
        ));
        Ok(Source::Samples { pcm, realtime })
    }
}

/// What changed since the last poll.
#[derive(Debug, PartialEq)]
pub enum VoiceEvent {
    /// The microphone records.
    Listening,
    Transcript,
    /// Dictation finished with this text; the models are already unloaded.
    Ready(String),
    NoSpeech,
    Notice(String),
    /// No microphone, no access to it or another app holds it: typing still
    /// works, so this is a hint and not an error. `denied` means the privacy
    /// settings block it, which the user can change.
    MicUnavailable {
        text: String,
        denied: bool,
    },
    Failed(String),
    /// Microphone closed and engine released. Always last.
    Ended,
}

pub struct Voice {
    dictation: Dictation,
    events: Receiver<DictationEvent>,
    pub mode: Mode,
    /// Finished segments.
    pub committed: String,
    /// Live preview of the open segment.
    pub partial: String,
    pub listening: bool,
    stopping: bool,
    /// When the last final segment's speech ended, for the send latency.
    pub speech_end: Option<Instant>,
    started: Instant,
    /// The VAD has heard speech at least once.
    speech_seen: bool,
}

/// A push-to-talk key let go sooner than this, before anything was said,
/// was a press to open the pill rather than to talk.
const SHORT_HOLD_MS: u128 = 1000;

impl Voice {
    /// Starts recording at once; the engine loads in parallel. `prefix`: audio from
    /// before the microphone opened (the pill after the wake word), only for the
    /// microphone.
    pub fn start(
        cfg: &Speech,
        mode: Mode,
        source: Source,
        prefix: Option<PrefixLink>,
        notify: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Voice, SpeechError> {
        let models = ModelPaths::new(emberwick_core::paths::models_dir());
        let mut kind = match cfg.engine {
            SpeechEngineKind::Parakeet => EngineKind::Parakeet,
            SpeechEngineKind::Whisper => EngineKind::Whisper,
        };
        if !kind.is_available() {
            // The settings may offer Whisper although this build lacks it;
            // a working dictation beats an error message.
            warn!("Spracherkennung {kind} nicht enthalten, nehme Parakeet");
            kind = EngineKind::Parakeet;
        }
        let input = match source {
            Source::Microphone => AudioInput::Microphone(Default::default()),
            Source::Samples { pcm, realtime } => AudioInput::Samples { pcm, realtime },
        };
        let mut dc = DictationConfig::new(
            EngineChoice::recommended(kind, &models).with_language(&cfg.language),
            models.silero_vad(),
            OrtRuntime::Dll(emberwick_core::paths::ort_dll()),
        );
        if matches!(input, AudioInput::Microphone(_)) {
            dc.prefix = prefix;
        }
        dc.input = input;
        dc.notify = notify;
        let silence = cfg.silence_ms.clamp(200, 5000);
        dc.settings = DictationSettings {
            mode,
            segment_silence_ms: silence,
            send_silence_ms: cfg.send_after_ms.clamp(silence, 10_000),
            ..DictationSettings::default()
        };
        let (dictation, events) = Dictation::start(dc)?;
        info!("Diktat gestartet ({kind}, {mode:?})");
        Ok(Voice {
            dictation,
            events,
            mode,
            committed: String::new(),
            partial: String::new(),
            listening: false,
            stopping: false,
            speech_end: None,
            started: Instant::now(),
            speech_seen: false,
        })
    }

    pub fn poll(&mut self) -> Vec<VoiceEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                DictationEvent::Listening { .. } => {
                    self.listening = true;
                    out.push(VoiceEvent::Listening);
                }
                DictationEvent::EngineReady { engine, load_ms } => {
                    info!("Spracherkennung {engine} geladen in {load_ms} ms");
                }
                DictationEvent::SpeechStarted => self.speech_seen = true,
                DictationEvent::Level(_) => {}
                DictationEvent::Partial { text, .. } => {
                    self.partial = text;
                    out.push(VoiceEvent::Transcript);
                }
                DictationEvent::Final {
                    transcript, timing, ..
                } => {
                    self.committed = transcript;
                    self.partial.clear();
                    if let Some(ms) = timing.latency_ms {
                        self.speech_end =
                            Instant::now().checked_sub(std::time::Duration::from_millis(ms as u64));
                    }
                    info!(
                        "Segment fertig: {} ms Audio, Dekodieren {} ms, Latenz {:?} ms",
                        timing.audio_ms, timing.decode_ms, timing.latency_ms
                    );
                    out.push(VoiceEvent::Transcript);
                }
                DictationEvent::ReadyToSend(text) => out.push(VoiceEvent::Ready(text)),
                DictationEvent::NoSpeech => out.push(VoiceEvent::NoSpeech),
                DictationEvent::Warning(w) => out.push(VoiceEvent::Notice(w.to_string())),
                DictationEvent::Error(e) => {
                    warn!("Diktat fehlgeschlagen: {e}");
                    out.push(match mic_unavailable_text(&e) {
                        Some(text) => VoiceEvent::MicUnavailable {
                            text,
                            denied: e == SpeechError::MicrophoneAccessDenied,
                        },
                        None => VoiceEvent::Failed(e.to_string()),
                    });
                }
                DictationEvent::Ended => out.push(VoiceEvent::Ended),
            }
        }
        out
    }

    /// Transcribes what was recorded so far, then `Ready` or `NoSpeech`.
    pub fn stop(&mut self) {
        if !self.stopping {
            self.stopping = true;
            self.dictation.stop();
        }
    }

    /// Push-to-talk key released: transcribe and send, or, after a short
    /// press without speech, keep listening until a pause instead of ending
    /// with nothing. Returns true in the second case.
    pub fn release(&mut self) -> bool {
        let short = self.started.elapsed().as_millis() < SHORT_HOLD_MS;
        if self.mode == Mode::PushToTalk && short && !self.speech_seen && !self.stopping {
            self.mode = Mode::Continuous;
            self.dictation.continue_hands_free();
            return true;
        }
        self.stop();
        false
    }

    /// Smoothed input level, 0..=1.
    pub fn level(&self) -> f32 {
        self.dictation.level().level
    }

    /// The full text heard so far, finished or not.
    pub fn heard(&self) -> String {
        join_words(&self.committed, &self.partial)
    }
}

pub fn join_words(a: &str, b: &str) -> String {
    match (a.trim(), b.trim()) {
        ("", b) => b.to_string(),
        (a, "") => a.to_string(),
        (a, b) => format!("{a} {b}"),
    }
}

/// Hint for a dictation that cannot start; the keyboard still works.
pub fn start_error_text(e: &SpeechError) -> String {
    match e {
        SpeechError::ModelMissing(_) => emberwick_core::tr!(
            "Die Spracherkennung ist nicht installiert. Du kannst tippen oder die Modelle in {runtime} unter „Modelle“ herunterladen.",
            "Speech recognition isn't installed. You can type, or download the models in {runtime} under \"Models\".",
            runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
        ),
        SpeechError::RuntimeMissing { .. } => emberwick_core::tr!(
            "Die Spracherkennung kann nicht starten (ONNX Runtime fehlt). Du kannst tippen.",
            "Speech recognition can't start (ONNX Runtime is missing). You can type."
        )
        .into(),
        other => other.to_string(),
    }
}

/// Hint for a microphone that can't be used, pointing to the keyboard.
/// `None` for errors that are not about the microphone itself.
pub fn mic_unavailable_text(e: &SpeechError) -> Option<String> {
    let text = match e {
        SpeechError::NoMicrophone => emberwick_core::tr!(
            "Kein Mikrofon gefunden. Du kannst deine Frage eintippen.",
            "No microphone found. You can type your question."
        ),
        SpeechError::MicrophoneAccessDenied => emberwick_core::tr!(
            "Kein Zugriff auf das Mikrofon. Du kannst deine Frage eintippen oder den Zugriff in den Einstellungen erlauben.",
            "No access to the microphone. You can type your question, or allow access in Settings."
        ),
        SpeechError::MicrophoneInUse => emberwick_core::tr!(
            "Eine andere App belegt das Mikrofon. Du kannst deine Frage eintippen.",
            "Another app is using the microphone. You can type your question."
        ),
        _ => return None,
    };
    Some(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_join_with_one_space() {
        assert_eq!(join_words("Wie wird", "das Wetter"), "Wie wird das Wetter");
        assert_eq!(join_words("", " das "), "das");
        assert_eq!(join_words("fertig ", ""), "fertig");
    }

    #[test]
    fn missing_models_give_a_keyboard_hint() {
        let t = start_error_text(&SpeechError::ModelMissing("x".into()));
        assert!(t.contains("tippen"));
    }

    #[test]
    fn an_unusable_microphone_points_to_the_keyboard() {
        for e in [
            SpeechError::NoMicrophone,
            SpeechError::MicrophoneAccessDenied,
            SpeechError::MicrophoneInUse,
        ] {
            let t = mic_unavailable_text(&e).expect("microphone error");
            assert!(t.contains("eintippen"), "{t}");
        }
        assert_eq!(
            mic_unavailable_text(&SpeechError::MicrophoneDisconnected),
            None
        );
    }
}
