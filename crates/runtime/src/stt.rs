//! `stt.transcribe`: speech recognition (Parakeet by default, as in the `speech`
//! settings) on a WAV file or raw 16-bit PCM.

use std::path::PathBuf;

use emberwick_core::tr;
use serde_json::{Value, json};

use emberwick_core::config::{Config, SpeechEngineKind};
use emberwick_core::warn;
use emberwick_runtime_client::protocol::{base64, code};
use emberwick_speech::resample::Resampler;
use emberwick_speech::vad::SileroVad;
use emberwick_speech::{
    DictationSettings, EngineChoice, EngineKind, ModelPaths, OrtRuntime, RecordingTranscript,
    SAMPLE_RATE, Segment, SpeechEngine, SpeechError,
};

use super::rpc::{Params, RpcError};

/// One hour; at 16 kHz the samples alone take 230 MB.
pub const MAX_AUDIO_MS: u64 = 60 * 60 * 1000;

pub struct Models {
    engine: Box<dyn SpeechEngine>,
    vad: SileroVad,
    pub kind: EngineKind,
}

/// The engine the settings ask for, or Parakeet if this build lacks it.
pub fn engine_kind(cfg: &Config) -> EngineKind {
    let kind = match cfg.speech.engine {
        SpeechEngineKind::Parakeet => EngineKind::Parakeet,
        SpeechEngineKind::Whisper => EngineKind::Whisper,
    };
    if kind.is_available() {
        kind
    } else {
        EngineKind::Parakeet
    }
}

/// The settings as this build can follow them: the engine it really runs, so
/// the module asks for that engine's models.
pub fn effective(cfg: &Config) -> Config {
    let mut cfg = cfg.clone();
    cfg.speech.engine = match engine_kind(&cfg) {
        EngineKind::Whisper => SpeechEngineKind::Whisper,
        _ => SpeechEngineKind::Parakeet,
    };
    cfg
}

fn model_paths() -> ModelPaths {
    ModelPaths::new(emberwick_core::paths::models_dir())
}

fn choice(cfg: &Config) -> EngineChoice {
    EngineChoice::recommended(engine_kind(cfg), &model_paths()).with_language(&cfg.speech.language)
}

fn speech_error(e: SpeechError) -> RpcError {
    match e {
        SpeechError::ModelMissing(path) => RpcError::new(
            code::MODEL_MISSING,
            tr!(
                "Die Spracherkennung ist nicht installiert. {hint}",
                "Speech recognition isn't installed. {hint}",
                hint = super::modules::install_hint()
            ),
        )
        .with_data(json!({ "module": "stt", "missing": [path.display().to_string()] })),
        SpeechError::RuntimeMissing { .. } | SpeechError::EngineUnavailable(_) => {
            RpcError::unavailable(e.to_string())
        }
        SpeechError::Audio(_) | SpeechError::UnsupportedFormat(_) => {
            RpcError::invalid_input(e.to_string())
        }
        other => RpcError::failed(other.to_string()),
    }
}

pub fn load(cfg: &Config) -> Result<Models, RpcError> {
    let ort = OrtRuntime::Dll(emberwick_core::paths::ort_dll());
    let env = ort.environment().map_err(speech_error)?;
    let vad = SileroVad::load(&env, &model_paths().silero_vad()).map_err(speech_error)?;
    let choice = choice(cfg);
    let kind = choice.kind().unwrap_or(EngineKind::Parakeet);
    if effective(cfg).speech.engine != cfg.speech.engine {
        warn!(
            "Spracherkennung {:?} nicht enthalten, nehme {kind}",
            cfg.speech.engine
        );
    }
    let engine = choice.load(&ort).map_err(speech_error)?;
    Ok(Models { engine, vad, kind })
}

pub enum Source {
    Path(PathBuf),
    Wav(Vec<u8>),
    Pcm16 {
        bytes: Vec<u8>,
        sample_rate: u32,
        channels: u16,
    },
}

pub struct Request {
    pub source: Source,
    /// Send `stt.segment` notifications while transcribing.
    pub notify: bool,
}

pub fn parse(p: &Params) -> Result<Request, RpcError> {
    let audio = p.object("audio")?;
    let b64 = |key: &'static str| -> Result<Vec<u8>, RpcError> {
        base64::decode(audio.str(key)?.unwrap_or_default()).map_err(|e| {
            RpcError::invalid_params(tr!(
                "„audio.{key}“ ist kein gültiges Base64: {e}",
                "\"audio.{key}\" isn't valid Base64: {e}",
                key = key,
                e = e
            ))
        })
    };
    let source = match audio.one_of(&["path", "wav_base64", "pcm16_base64"])? {
        "path" => Source::Path(super::absolute_path(
            audio.str("path")?.unwrap_or_default(),
            "audio.path",
        )?),
        "wav_base64" => Source::Wav(b64("wav_base64")?),
        _ => {
            let Some(sample_rate) = audio.u32("sample_rate", 8_000..=192_000)? else {
                return Err(RpcError::invalid_params(tr!(
                    "Zu „audio.pcm16_base64“ gehört „sample_rate“.",
                    "\"audio.pcm16_base64\" needs \"sample_rate\"."
                )));
            };
            let channels = audio.u32("channels", 1..=8)?.unwrap_or(1) as u16;
            let bytes = b64("pcm16_base64")?;
            if bytes.len() % (2 * channels as usize) != 0 {
                return Err(RpcError::invalid_input(tr!(
                    "„audio.pcm16_base64“ endet mitten in einem Sample (16 Bit je Kanal).",
                    "\"audio.pcm16_base64\" ends in the middle of a sample (16 bits per channel)."
                )));
            }
            Source::Pcm16 {
                bytes,
                sample_rate,
                channels,
            }
        }
    };
    let notify = p.bool("notify")?.unwrap_or(false);
    Ok(Request { source, notify })
}

fn too_long(ms: u64) -> RpcError {
    RpcError::invalid_input(tr!(
        "Die Aufnahme ist mit {len} min zu lang (höchstens {max} min).",
        "The recording is too long at {len} min (at most {max} min).",
        len = ms / 60_000,
        max = MAX_AUDIO_MS / 60_000
    ))
}

/// 16 kHz mono samples, checked against the length limit before the bulk of the
/// work where the format allows it.
pub fn decode(source: Source) -> Result<Vec<f32>, RpcError> {
    let pcm = match source {
        Source::Path(path) => {
            // The client's file is readable for this request only.
            let _grant = emberwick_core::files::grant_read(&path).map_err(|e| {
                RpcError::invalid_input(tr!(
                    "Keine lesbare WAV-Datei: {e}",
                    "Not a readable WAV file: {e}",
                    e = e
                ))
            })?;
            let info = emberwick_speech::wav::probe(&path).map_err(|e| {
                RpcError::invalid_input(tr!(
                    "Keine lesbare WAV-Datei: {e}",
                    "Not a readable WAV file: {e}",
                    e = e
                ))
            })?;
            if info.duration_ms > MAX_AUDIO_MS {
                return Err(too_long(info.duration_ms));
            }
            emberwick_speech::wav::load_16k_mono(&path).map_err(speech_error)?
        }
        Source::Wav(bytes) => {
            emberwick_speech::wav::decode_16k_mono(&bytes).map_err(speech_error)?
        }
        Source::Pcm16 {
            bytes,
            sample_rate,
            channels,
        } => {
            let frames = bytes.len() / (2 * channels as usize);
            let ms = frames as u64 * 1000 / sample_rate as u64;
            if ms > MAX_AUDIO_MS {
                return Err(too_long(ms));
            }
            let mono: Vec<f32> = bytes
                .chunks_exact(2 * channels as usize)
                .map(|frame| {
                    frame
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|s| i16::from_le_bytes(*s) as f32 / 32_768.0)
                        .sum::<f32>()
                        / channels as f32
                })
                .collect();
            let mut resampler =
                Resampler::new(sample_rate, SAMPLE_RATE as u32).map_err(RpcError::invalid_input)?;
            let mut out = Vec::with_capacity(frames * SAMPLE_RATE / sample_rate as usize + 64);
            resampler.process(&mono, &mut out);
            resampler.flush(&mut out);
            out
        }
    };
    let ms = pcm.len() as u64 * 1000 / SAMPLE_RATE as u64;
    if ms > MAX_AUDIO_MS {
        return Err(too_long(ms));
    }
    Ok(pcm)
}

pub fn transcribe(
    models: &mut Models,
    pcm: &[f32],
    on_segment: &mut dyn FnMut(&Segment),
    keep_going: &dyn Fn() -> bool,
) -> Result<RecordingTranscript, RpcError> {
    emberwick_speech::transcribe_recording(
        models.engine.as_mut(),
        &mut models.vad,
        pcm,
        &DictationSettings::default(),
        on_segment,
        keep_going,
    )
    .map_err(speech_error)
}

pub fn segment_json(s: &Segment) -> Value {
    json!({ "start_ms": s.start_ms, "end_ms": s.end_ms, "text": s.text })
}

pub fn result_json(t: &RecordingTranscript, pcm_len: usize, kind: EngineKind) -> Value {
    json!({
        "text": t.text,
        "segments": t.segments.iter().map(segment_json).collect::<Vec<_>>(),
        "duration_ms": pcm_len as u64 * 1000 / SAMPLE_RATE as u64,
        "engine": kind.id(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_json(v: Value) -> Result<Request, RpcError> {
        let map = v.as_object().unwrap().clone();
        parse(&Params::new(&map))
    }

    #[test]
    fn audio_sources_are_validated() {
        let r = parse_json(json!({"audio": {"pcm16_base64": base64::encode(&[0u8; 8]), "sample_rate": 16000}, "notify": true})).unwrap();
        assert!(r.notify);
        assert!(matches!(
            r.source,
            Source::Pcm16 {
                channels: 1,
                sample_rate: 16000,
                ..
            }
        ));

        let code_of = |v: Value| parse_json(v).err().unwrap().code;
        assert_eq!(code_of(json!({})), code::INVALID_PARAMS);
        assert_eq!(
            code_of(json!({"audio": {"path": "x.wav", "wav_base64": ""}})),
            code::INVALID_PARAMS
        );
        assert_eq!(
            code_of(json!({"audio": {"pcm16_base64": "AAAA"}})),
            code::INVALID_PARAMS,
            "rate missing"
        );
        assert_eq!(
            code_of(json!({"audio": {"pcm16_base64": "AAAA", "sample_rate": 100}})),
            code::INVALID_PARAMS
        );
        assert_eq!(
            code_of(
                json!({"audio": {"pcm16_base64": base64::encode(&[0u8; 3]), "sample_rate": 16000}})
            ),
            code::INVALID_INPUT
        );
        assert_eq!(
            code_of(json!({"audio": {"path": "relativ.wav"}})),
            code::INVALID_PARAMS
        );
    }

    #[test]
    fn pcm16_is_downmixed_and_resampled() {
        // 0.5 s of 48 kHz stereo: left +0.5, right -0.25.
        let mut bytes = Vec::new();
        for _ in 0..24_000 {
            bytes.extend_from_slice(&16_384i16.to_le_bytes());
            bytes.extend_from_slice(&(-8_192i16).to_le_bytes());
        }
        let pcm = decode(Source::Pcm16 {
            bytes,
            sample_rate: 48_000,
            channels: 2,
        })
        .unwrap();
        assert!((7_900..=8_100).contains(&pcm.len()), "{}", pcm.len());
        assert!((pcm[4_000] - 0.125).abs() < 0.01);
    }

    #[test]
    fn unreadable_audio_is_an_input_error() {
        let missing = Source::Path(std::path::PathBuf::from(r"C:\emberwick-gibt-es-nicht\ton.wav"));
        assert_eq!(decode(missing).err().unwrap().code, code::INVALID_INPUT);
        assert_eq!(
            decode(Source::Wav(b"RIFF kaputt".to_vec()))
                .err()
                .unwrap()
                .code,
            code::INVALID_INPUT
        );
    }
}
