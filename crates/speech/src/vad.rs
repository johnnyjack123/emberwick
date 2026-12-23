//! Voice activity detection: Silero VAD (v5/v6 ONNX) plus a hysteresis state
//! machine that turns per-frame speech probabilities into "speech started" /
//! "speech ended".
//!
//! VAD and ASR are deliberately separate: the VAD is tiny (2 MB, ~0.15 ms per
//! 32 ms frame) and runs on every captured frame, while the expensive ASR
//! engine only runs when the VAD says there is something worth decoding.

use std::path::Path;

use ort::environment::Environment;
use ort::session::Session;
use ort::value::TensorRef;

use crate::engine::SAMPLE_RATE;
use crate::error::SpeechError;
use crate::ort_env::{self, SessionOpts};

/// Per-frame speech probabilities for 16 kHz mono audio.
pub trait VoiceDetector: Send {
    /// Samples per decision.
    fn frame_len(&self) -> usize;

    /// Feeds audio of any length and appends `(frame_end_sample, probability)`
    /// for every completed frame. Sample indices count from the last reset.
    fn push(&mut self, samples: &[f32], out: &mut Vec<(usize, f32)>) -> Result<(), SpeechError>;

    fn reset(&mut self);
}

/// Silero is trained on exactly 512-sample windows at 16 kHz.
pub const SILERO_FRAME: usize = 512;
/// v5+ expects the last 64 samples of the previous window prepended.
const CONTEXT: usize = 64;
const STATE_LEN: usize = 2 * 128;

pub struct SileroVad {
    session: Session,
    state: Vec<f32>,
    context: [f32; CONTEXT],
    /// Samples that do not yet fill a whole frame (capture packets are
    /// typically 10 ms, not 32 ms).
    pending: Vec<f32>,
    processed: usize,
    /// Some exports declare `sr` as a scalar, others as shape [1].
    sr_is_scalar: bool,
    input: Vec<f32>,
}

impl SileroVad {
    pub fn load(env: &Environment, model: &Path) -> Result<Self, SpeechError> {
        // One thread: the model is so small that thread-pool handoff costs
        // more than it saves.
        let session = ort_env::load_session(env, model, SessionOpts::threads(1))?;
        let sr_is_scalar = session
            .inputs()
            .iter()
            .find(|i| i.name() == "sr")
            .and_then(|i| i.dtype().tensor_shape().map(|s| s.is_empty()))
            .unwrap_or(true);
        Ok(Self {
            session,
            state: vec![0.0; STATE_LEN],
            context: [0.0; CONTEXT],
            pending: Vec::with_capacity(SILERO_FRAME * 2),
            processed: 0,
            sr_is_scalar,
            input: vec![0.0; CONTEXT + SILERO_FRAME],
        })
    }

    /// Runs the model on `self.input` (context + one frame).
    fn infer(&mut self) -> Result<f32, SpeechError> {
        let sr = [SAMPLE_RATE as i64];
        let sr_shape: Vec<i64> = if self.sr_is_scalar { vec![] } else { vec![1] };
        let outputs = self.session.run(ort::inputs![
            "input" => TensorRef::from_array_view(([1usize, CONTEXT + SILERO_FRAME], &self.input[..]))?,
            "state" => TensorRef::from_array_view(([2usize, 1, 128], &self.state[..]))?,
            "sr" => TensorRef::from_array_view((sr_shape, &sr[..]))?,
        ])?;
        let (_, prob) = outputs["output"].try_extract_tensor::<f32>()?;
        let prob = prob[0];
        let (_, state) = outputs["stateN"].try_extract_tensor::<f32>()?;
        self.state.copy_from_slice(state);
        self.context.copy_from_slice(&self.input[SILERO_FRAME..]);
        Ok(prob)
    }
}

impl VoiceDetector for SileroVad {
    fn frame_len(&self) -> usize {
        SILERO_FRAME
    }

    fn push(&mut self, samples: &[f32], out: &mut Vec<(usize, f32)>) -> Result<(), SpeechError> {
        self.pending.extend_from_slice(samples);
        let mut offset = 0;
        while self.pending.len() - offset >= SILERO_FRAME {
            self.input[..CONTEXT].copy_from_slice(&self.context);
            self.input[CONTEXT..].copy_from_slice(&self.pending[offset..offset + SILERO_FRAME]);
            let p = self.infer()?;
            offset += SILERO_FRAME;
            self.processed += SILERO_FRAME;
            out.push((self.processed, p));
        }
        self.pending.drain(..offset);
        Ok(())
    }

    fn reset(&mut self) {
        self.state.fill(0.0);
        self.context = [0.0; CONTEXT];
        self.pending.clear();
        self.processed = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadConfig {
    /// Probability above which a frame counts as speech.
    pub threshold: f32,
    /// Lower exit threshold (hysteresis) so a segment is not split on every
    /// slightly quieter syllable.
    pub neg_threshold: f32,
    /// Silence needed before a segment is closed; `None` never closes one
    /// (push-to-talk). Main knob for "how fast does the final text appear"
    /// vs. "does a breathing pause end my sentence".
    pub min_silence_ms: Option<u32>,
    /// Audio kept before the detected start and after the detected end;
    /// Silero fires a little late, and cut-off consonants hurt accuracy.
    pub speech_pad_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            threshold: 0.5,
            neg_threshold: 0.35,
            min_silence_ms: Some(600),
            speech_pad_ms: 200,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadEvent {
    /// `start` already includes the padding.
    SpeechStart { start: usize },
    /// `end` is the padded end of the segment, `speech_end` the unpadded one.
    /// The event fires `min_silence_ms` after `speech_end`.
    SpeechEnd { end: usize, speech_end: usize },
}

/// Same logic as Silero's reference `VADIterator`, in samples.
#[derive(Debug, Clone)]
pub struct VadSegmenter {
    cfg: VadConfig,
    frame: usize,
    triggered: bool,
    temp_end: usize,
}

const SAMPLES_PER_MS: usize = SAMPLE_RATE / 1000;

impl VadSegmenter {
    pub fn new(cfg: VadConfig, frame_len: usize) -> Self {
        Self {
            cfg,
            frame: frame_len,
            triggered: false,
            temp_end: 0,
        }
    }

    pub fn in_speech(&self) -> bool {
        self.triggered
    }

    /// `None` keeps a segment open until the caller closes it (push-to-talk).
    pub fn set_min_silence(&mut self, ms: Option<u32>) {
        self.cfg.min_silence_ms = ms;
    }

    pub fn update(&mut self, frame_end: usize, prob: f32) -> Option<VadEvent> {
        let pad = self.cfg.speech_pad_ms as usize * SAMPLES_PER_MS;
        if prob >= self.cfg.threshold && self.temp_end != 0 {
            self.temp_end = 0;
        }
        if prob >= self.cfg.threshold && !self.triggered {
            self.triggered = true;
            let start = frame_end.saturating_sub(self.frame + pad);
            return Some(VadEvent::SpeechStart { start });
        }
        if prob < self.cfg.neg_threshold && self.triggered {
            if self.temp_end == 0 {
                self.temp_end = frame_end;
            }
            let min_silence = self.cfg.min_silence_ms? as usize * SAMPLES_PER_MS;
            if frame_end - self.temp_end >= min_silence {
                let speech_end = self.temp_end.saturating_sub(self.frame);
                self.temp_end = 0;
                self.triggered = false;
                return Some(VadEvent::SpeechEnd {
                    end: speech_end + pad,
                    speech_end,
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(seg: &mut VadSegmenter, probs: &[f32]) -> Vec<(usize, VadEvent)> {
        probs
            .iter()
            .enumerate()
            .filter_map(|(i, &p)| seg.update((i + 1) * SILERO_FRAME, p).map(|e| (i, e)))
            .collect()
    }

    #[test]
    fn segment_opens_and_closes_after_min_silence() {
        let mut seg = VadSegmenter::new(VadConfig::default(), SILERO_FRAME);
        // 10 silent frames, 30 speech frames, 30 silent frames (960 ms).
        let mut probs = vec![0.05; 10];
        probs.extend(vec![0.9; 30]);
        probs.extend(vec![0.05; 30]);
        let ev = run(&mut seg, &probs);
        assert_eq!(ev.len(), 2);
        let pad = 200 * SAMPLES_PER_MS;
        assert_eq!(
            ev[0],
            (
                10,
                VadEvent::SpeechStart {
                    start: 11 * SILERO_FRAME - SILERO_FRAME - pad
                }
            )
        );
        let (frame, VadEvent::SpeechEnd { end, speech_end }) = ev[1] else {
            panic!("expected end")
        };
        assert_eq!(speech_end, 40 * SILERO_FRAME);
        assert_eq!(end, speech_end + pad);
        // 600 ms of silence = 18.75 frames, so the 19th silent frame closes.
        assert_eq!(frame, 40 + 19);
    }

    #[test]
    fn hysteresis_keeps_segment_open_between_thresholds() {
        let mut seg = VadSegmenter::new(VadConfig::default(), SILERO_FRAME);
        let mut probs = vec![0.9; 5];
        probs.extend(vec![0.4; 40]);
        let ev = run(&mut seg, &probs);
        assert_eq!(ev.len(), 1);
        assert!(seg.in_speech());
    }

    #[test]
    fn push_to_talk_never_closes() {
        let cfg = VadConfig {
            min_silence_ms: None,
            ..VadConfig::default()
        };
        let mut seg = VadSegmenter::new(cfg, SILERO_FRAME);
        let mut probs = vec![0.9; 5];
        probs.extend(vec![0.0; 200]);
        assert_eq!(run(&mut seg, &probs).len(), 1);
        assert!(seg.in_speech());
    }
}
