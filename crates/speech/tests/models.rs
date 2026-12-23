//! End-to-end tests with the real models and the spike's test audio. They
//! skip (and pass) when models, ONNX Runtime or test data are not on this
//! machine; see `paths::dev` for where they are looked up and
//! `emberwick_core::test_assets` for how CI reports skips.

use std::path::PathBuf;

use emberwick_core::test_assets::{self, ORT, PARAKEET_MODEL, TEST_AUDIO, VAD_MODEL};
use emberwick_speech::paths::dev;
use emberwick_speech::vad::{SileroVad, VoiceDetector};
use emberwick_speech::wav::{comfort_noise, load_16k_mono};
use emberwick_speech::{
    AudioInput, Dictation, DictationConfig, DictationEvent, EngineChoice, EngineKind, Mode,
    OrtRuntime, SAMPLE_RATE,
};

fn hedda(n: u32) -> PathBuf {
    dev::testdata_dir()
        .join("hedda")
        .join(format!("hedda_{n:02}.wav"))
}

/// What a test needs besides ONNX Runtime.
#[derive(Clone, Copy)]
enum Needs {
    Runtime,
    Vad,
    VadAndAudio,
    ParakeetAndAudio,
    Everything,
}

/// The runtime if this machine has what `needs` names, else `None` (the test
/// then skips, see `emberwick_core::test_assets`).
#[track_caller]
fn setup(needs: Needs) -> Option<OrtRuntime> {
    let models = dev::model_paths();
    let ort = dev::ort_dll();
    let vad = models.silero_vad();
    let parakeet = models.parakeet_dir().join("encoder-model.int8.onnx");
    let audio = hedda(1);
    let mut check = vec![(ORT, ort.as_path())];
    if matches!(needs, Needs::Vad | Needs::VadAndAudio | Needs::Everything) {
        check.push((VAD_MODEL, &vad));
    }
    if matches!(needs, Needs::ParakeetAndAudio | Needs::Everything) {
        check.push((PARAKEET_MODEL, &parakeet));
    }
    if !matches!(needs, Needs::Runtime | Needs::Vad) {
        check.push((TEST_AUDIO, &audio));
    }
    test_assets::available(&check).then(|| OrtRuntime::Dll(ort.clone()))
}

fn parakeet() -> EngineChoice {
    EngineChoice::recommended(EngineKind::Parakeet, &dev::model_paths())
}

#[test]
fn parakeet_transcribes_german() {
    let Some(ort) = setup(Needs::ParakeetAndAudio) else {
        return;
    };
    let mut engine = parakeet().load(&ort).unwrap();
    let text = engine
        .transcribe(&load_16k_mono(&hedda(1)).unwrap())
        .unwrap()
        .text;
    assert_eq!(text, "Wie wird das Wetter morgen in München?");
    assert!(engine.transcribe(&[]).unwrap().text.is_empty());
}

#[test]
fn environment_is_created_once_and_reused() {
    let Some(ort) = setup(Needs::Runtime) else {
        return;
    };
    let first = format!("{:?}", ort.environment().unwrap());
    let again = format!(
        "{:?}",
        OrtRuntime::Dll(dev::ort_dll()).environment().unwrap()
    );
    assert_eq!(first, again);
    // Sharing an environment does not replace the one already in use.
    let shared = emberwick_speech::ort_env::current().unwrap();
    emberwick_speech::ort_env::share(shared);
    assert_eq!(
        format!("{:?}", emberwick_speech::ort_env::current().unwrap()),
        first
    );
}

fn silero(ort: &OrtRuntime) -> SileroVad {
    SileroVad::load(
        &ort.environment().unwrap(),
        &dev::model_paths().silero_vad(),
    )
    .unwrap()
}

// Split from the speech half so CI, which has the model but not the audio,
// still runs the model.
#[test]
fn silero_ignores_noise() {
    let Some(ort) = setup(Needs::Vad) else { return };
    let mut probs = Vec::new();
    silero(&ort)
        .push(&comfort_noise(SAMPLE_RATE, &mut 1), &mut probs)
        .unwrap();
    assert!(probs.iter().all(|&(_, p)| p < 0.35), "{probs:?}");
}

#[test]
fn silero_hears_speech() {
    let Some(ort) = setup(Needs::VadAndAudio) else {
        return;
    };
    let mut probs = Vec::new();
    silero(&ort)
        .push(&load_16k_mono(&hedda(1)).unwrap(), &mut probs)
        .unwrap();
    assert!(probs.iter().filter(|&&(_, p)| p > 0.5).count() > 20);
}

fn run_dictation(cfg: DictationConfig) -> Vec<DictationEvent> {
    let (_d, events) = Dictation::start(cfg).unwrap();
    events
        .into_iter()
        .filter(|e| !matches!(e, DictationEvent::Level(_)))
        .collect()
}

fn speech_with_pauses(clips: &[u32], pause_ms: usize, tail_ms: usize) -> Vec<f32> {
    let mut seed = 3;
    let mut audio = comfort_noise(SAMPLE_RATE / 2, &mut seed);
    for &n in clips {
        audio.extend(load_16k_mono(&hedda(n)).unwrap());
        audio.extend(comfort_noise(SAMPLE_RATE * pause_ms / 1000, &mut seed));
    }
    audio.extend(comfort_noise(SAMPLE_RATE * tail_ms / 1000, &mut seed));
    audio
}

#[test]
fn continuous_dictation_ends_with_ready_to_send() {
    let Some(ort) = setup(Needs::Everything) else {
        return;
    };
    let mut cfg = DictationConfig::new(parakeet(), dev::model_paths().silero_vad(), ort);
    // Hedda clips end with ~0.8 s of quiet: enough to close a segment, too
    // little to send.
    cfg.input = AudioInput::Samples {
        pcm: speech_with_pauses(&[1, 8], 0, 1500),
        realtime: false,
    };
    cfg.raise_priority = false;
    let events = run_dictation(cfg);

    assert!(
        matches!(events.first(), Some(DictationEvent::Listening { .. })),
        "{events:?}"
    );
    assert_eq!(events.last(), Some(&DictationEvent::Ended));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DictationEvent::EngineReady { .. }))
    );
    let finals = events
        .iter()
        .filter(|e| matches!(e, DictationEvent::Final { .. }))
        .count();
    assert_eq!(finals, 2, "{events:?}");
    let Some(DictationEvent::ReadyToSend(text)) = events
        .iter()
        .find(|e| matches!(e, DictationEvent::ReadyToSend(_)))
    else {
        panic!("{events:?}")
    };
    assert!(
        text.starts_with("Wie wird das Wetter morgen in München?"),
        "{text}"
    );
}

#[test]
fn push_to_talk_transcribes_everything_at_the_end() {
    let Some(ort) = setup(Needs::Everything) else {
        return;
    };
    let mut cfg = DictationConfig::new(parakeet(), dev::model_paths().silero_vad(), ort);
    // 1.5 s pauses would end a continuous dictation; push-to-talk keeps going.
    cfg.input = AudioInput::Samples {
        pcm: speech_with_pauses(&[1, 3], 1500, 200),
        realtime: false,
    };
    cfg.settings.mode = Mode::PushToTalk;
    cfg.raise_priority = false;
    let events = run_dictation(cfg);
    let finals: Vec<&DictationEvent> = events
        .iter()
        .filter(|e| matches!(e, DictationEvent::Final { .. }))
        .collect();
    assert_eq!(finals.len(), 1, "{events:?}");
    let Some(DictationEvent::ReadyToSend(text)) = events
        .iter()
        .find(|e| matches!(e, DictationEvent::ReadyToSend(_)))
    else {
        panic!("{events:?}")
    };
    assert!(
        text.contains("München") && text.contains("Prozessor"),
        "{text}"
    );
}

#[test]
fn missing_model_is_reported_before_recording() {
    let tmp = emberwick_core::files::TestDir::new("speech-no-models");
    let models = emberwick_speech::ModelPaths::new(tmp.join("models"));
    let cfg = DictationConfig::new(
        EngineChoice::recommended(EngineKind::Parakeet, &models),
        models.silero_vad(),
        OrtRuntime::Dll(dev::ort_dll()),
    );
    let err = Dictation::start(cfg).err().expect("must fail");
    assert!(matches!(
        err,
        emberwick_speech::SpeechError::ModelMissing(_)
    ));
    assert!(err.to_string().contains("nicht gefunden"));
}

/// Real-time feed of a 6.6 s sentence; `act` is called on the first partial.
fn interrupt_after_first_partial(
    act: impl Fn(&Dictation),
) -> (Vec<DictationEvent>, std::time::Duration) {
    let ort = OrtRuntime::Dll(dev::ort_dll());
    let mut cfg = DictationConfig::new(parakeet(), dev::model_paths().silero_vad(), ort);
    cfg.input = AudioInput::Samples {
        pcm: load_16k_mono(&hedda(4)).unwrap(),
        realtime: true,
    };
    cfg.raise_priority = false;
    let start = std::time::Instant::now();
    let (dictation, rx) = Dictation::start(cfg).unwrap();
    let mut events = Vec::new();
    for ev in rx {
        if matches!(ev, DictationEvent::Partial { .. })
            && !events
                .iter()
                .any(|e| matches!(e, DictationEvent::Partial { .. }))
        {
            act(&dictation);
        }
        if !matches!(ev, DictationEvent::Level(_)) {
            events.push(ev);
        }
    }
    (events, start.elapsed())
}

#[test]
fn stop_transcribes_what_was_said_so_far() {
    if setup(Needs::Everything).is_none() {
        return;
    }
    let (events, took) = interrupt_after_first_partial(|d| d.stop());
    let Some(DictationEvent::ReadyToSend(text)) = events
        .iter()
        .find(|e| matches!(e, DictationEvent::ReadyToSend(_)))
    else {
        panic!("{events:?}")
    };
    assert!(text.starts_with("Schreib"), "{text}");
    assert!(took.as_secs_f64() < 4.0, "{took:?}");
    let Some(DictationEvent::Final { timing, .. }) = events
        .iter()
        .find(|e| matches!(e, DictationEvent::Final { .. }))
    else {
        panic!("{events:?}")
    };
    assert!(timing.latency_ms.is_some_and(|l| l < 1000), "{timing:?}");
}

#[test]
fn cancel_discards_everything() {
    if setup(Needs::Everything).is_none() {
        return;
    }
    let (events, took) = interrupt_after_first_partial(|d| d.cancel());
    assert!(
        !events.iter().any(|e| matches!(
            e,
            DictationEvent::Final { .. } | DictationEvent::ReadyToSend(_)
        )),
        "{events:?}"
    );
    assert_eq!(events.last(), Some(&DictationEvent::Ended));
    assert!(took.as_secs_f64() < 4.0, "{took:?}");
}
