//! Whole recordings instead of a live microphone: the same VAD segmentation as
//! dictation, run synchronously on the caller's thread, every segment decoded
//! once. Used by the local runtime's `stt.transcribe`.

use std::time::Instant;

use super::DictationSettings;
use super::Mode;
use super::core::{Core, Out, samples_to_ms};
use crate::engine::{SAMPLE_RATE, SpeechEngine};
use crate::error::SpeechError;
use crate::vad::VoiceDetector;

/// One stretch of speech in a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Position in the recording, including the padding the VAD adds around speech.
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordingTranscript {
    /// All segments, joined by spaces.
    pub text: String,
    pub segments: Vec<Segment>,
}

/// Finished segments are decoded after every step, so the open part of the buffer
/// stays small and `on_segment` reports progress on long recordings.
const STEP: usize = SAMPLE_RATE / 2;

/// Transcribes 16 kHz mono audio. `on_segment` sees every segment as soon as it is
/// decoded; `keep_going` is asked between steps and ends the work with
/// [`SpeechError::Cancelled`] once it returns `false`.
///
/// `settings` supplies the VAD thresholds and segment lengths; mode and partials
/// are ignored.
pub fn transcribe_recording(
    engine: &mut dyn SpeechEngine,
    vad: &mut dyn VoiceDetector,
    pcm: &[f32],
    settings: &DictationSettings,
    on_segment: &mut dyn FnMut(&Segment),
    keep_going: &dyn Fn() -> bool,
) -> Result<RecordingTranscript, SpeechError> {
    let settings = DictationSettings {
        mode: Mode::Continuous,
        partials: false,
        ..*settings
    };
    vad.reset();
    let mut core = Core::new(settings, vad.frame_len());
    let clock = Instant::now();
    let now_ms = || clock.elapsed().as_secs_f64() * 1000.0;
    let mut out = Vec::new();
    let mut segments = Vec::new();
    let mut collect = |out: &mut Vec<Out>, segments: &mut Vec<Segment>| {
        for o in out.drain(..) {
            if let Out::Final {
                text, start, end, ..
            } = o
            {
                let segment = Segment {
                    start_ms: samples_to_ms(start),
                    end_ms: samples_to_ms(end.min(pcm.len())),
                    text,
                };
                on_segment(&segment);
                segments.push(segment);
            }
        }
    };
    for chunk in pcm.chunks(STEP) {
        if !keep_going() {
            return Err(SpeechError::Cancelled);
        }
        core.push_audio(chunk, vad, &mut out)?;
        core.decode_finals(engine, &now_ms, &mut out)?;
        collect(&mut out, &mut segments);
    }
    core.stop();
    core.decode_finals(engine, &now_ms, &mut out)?;
    collect(&mut out, &mut segments);
    let text = segments
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(RecordingTranscript { text, segments })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Transcript;

    const FRAME: usize = 512;

    /// Loud frames count as speech; deterministic and model-free.
    struct LoudnessVad {
        pending: Vec<f32>,
        processed: usize,
    }

    impl VoiceDetector for LoudnessVad {
        fn frame_len(&self) -> usize {
            FRAME
        }

        fn push(
            &mut self,
            samples: &[f32],
            out: &mut Vec<(usize, f32)>,
        ) -> Result<(), SpeechError> {
            self.pending.extend_from_slice(samples);
            while self.pending.len() >= FRAME {
                let frame: Vec<f32> = self.pending.drain(..FRAME).collect();
                self.processed += FRAME;
                let loud = frame.iter().map(|s| s.abs()).sum::<f32>() / FRAME as f32 > 0.1;
                out.push((self.processed, if loud { 0.9 } else { 0.05 }));
            }
            Ok(())
        }

        fn reset(&mut self) {
            self.pending.clear();
            self.processed = 0;
        }
    }

    /// Names a segment by its length in tenths of a second.
    struct LengthEngine;

    impl SpeechEngine for LengthEngine {
        fn name(&self) -> String {
            "length".into()
        }

        fn transcribe(&mut self, pcm: &[f32]) -> Result<Transcript, SpeechError> {
            Ok(Transcript {
                text: format!("w{}", pcm.len() * 10 / SAMPLE_RATE),
            })
        }
    }

    fn audio(parts: &[(f32, f32)]) -> Vec<f32> {
        parts
            .iter()
            .flat_map(|&(seconds, level)| {
                std::iter::repeat_n(level, (seconds * SAMPLE_RATE as f32) as usize)
            })
            .collect()
    }

    fn vad() -> LoudnessVad {
        LoudnessVad {
            // Left over from an earlier request: must not shift this one.
            pending: vec![0.5; 100],
            processed: 12_345,
        }
    }

    #[test]
    fn splits_at_pauses_and_reports_positions() {
        let pcm = audio(&[(1.0, 0.0), (2.0, 0.5), (1.5, 0.0), (1.0, 0.5), (0.3, 0.0)]);
        let mut seen = Vec::new();
        let result = transcribe_recording(
            &mut LengthEngine,
            &mut vad(),
            &pcm,
            &DictationSettings::default(),
            &mut |s| seen.push(s.clone()),
            &|| true,
        )
        .unwrap();
        assert_eq!(result.segments.len(), 2, "{result:?}");
        assert_eq!(seen, result.segments);
        let [a, b] = [&result.segments[0], &result.segments[1]];
        // The VAD pads 200 ms around speech and decides per 32 ms frame.
        assert!((750..=850).contains(&a.start_ms), "{a:?}");
        assert!((3100..=3300).contains(&a.end_ms), "{a:?}");
        assert!((4250..=4350).contains(&b.start_ms), "{b:?}");
        // The second segment is still open at the end and closes there.
        assert_eq!(b.end_ms, 5800);
        assert_eq!(result.text, format!("{} {}", a.text, b.text));
    }

    #[test]
    fn silence_gives_no_segments() {
        let pcm = audio(&[(3.0, 0.0)]);
        let result = transcribe_recording(
            &mut LengthEngine,
            &mut vad(),
            &pcm,
            &DictationSettings::default(),
            &mut |_| {},
            &|| true,
        )
        .unwrap();
        assert_eq!(result, RecordingTranscript::default());
    }

    #[test]
    fn cancelling_stops_early() {
        let pcm = audio(&[(5.0, 0.5)]);
        let err = transcribe_recording(
            &mut LengthEngine,
            &mut vad(),
            &pcm,
            &DictationSettings::default(),
            &mut |_| {},
            &|| false,
        )
        .unwrap_err();
        assert_eq!(err, SpeechError::Cancelled);
    }
}
