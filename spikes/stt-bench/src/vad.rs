//! Silero VAD (v5/v6 ONNX) plus a small hysteresis state machine that turns
//! per-frame speech probabilities into "speech started" / "speech ended".
//!
//! VAD and ASR are deliberately separate: the VAD is tiny (2 MB, ~0.1 ms per
//! 32 ms frame) and runs on every captured frame, while the expensive ASR
//! engine only runs when the VAD says there is something worth decoding.

use std::path::Path;

use anyhow::{anyhow, Result};
use ort::session::Session;
use ort::value::TensorRef;

use crate::ortrt::{self, SessionOpts};

/// Silero is trained on exactly 512-sample windows at 16 kHz.
pub const FRAME: usize = 512;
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
    /// Absolute sample index of the end of the last processed frame.
    processed: usize,
    /// Some exports declare `sr` as a scalar, others as shape [1].
    sr_is_scalar: bool,
    input: Vec<f32>,
}

impl SileroVad {
    pub fn new(model: &Path) -> Result<Self> {
        // One thread: the model is so small that thread-pool handoff costs
        // more than it saves.
        let session = ortrt::load_session(model, SessionOpts { intra_threads: 1, arena: false })?;
        let sr_is_scalar = session
            .inputs()
            .iter()
            .find(|i| i.name() == "sr")
            .and_then(|i| i.dtype().tensor_shape().map(|s| s.len() == 0))
            .unwrap_or(true);
        Ok(Self {
            session,
            state: vec![0.0; STATE_LEN],
            context: [0.0; CONTEXT],
            pending: Vec::with_capacity(FRAME * 2),
            processed: 0,
            sr_is_scalar,
            input: vec![0.0; CONTEXT + FRAME],
        })
    }

    pub fn reset(&mut self) {
        self.state.iter_mut().for_each(|x| *x = 0.0);
        self.context = [0.0; CONTEXT];
        self.pending.clear();
        self.processed = 0;
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Feeds an arbitrary-sized chunk. Returns `(frame_end_sample, prob)` for
    /// every completed 512-sample frame.
    pub fn push(&mut self, samples: &[f32]) -> Result<Vec<(usize, f32)>> {
        self.pending.extend_from_slice(samples);
        let mut out = Vec::new();
        let mut offset = 0;
        while self.pending.len() - offset >= FRAME {
            self.input[..CONTEXT].copy_from_slice(&self.context);
            self.input[CONTEXT..].copy_from_slice(&self.pending[offset..offset + FRAME]);
            let p = self.infer()?;
            offset += FRAME;
            self.processed += FRAME;
            out.push((self.processed, p));
        }
        self.pending.drain(..offset);
        Ok(out)
    }

    /// Runs the model on `self.input` (context + one frame).
    fn infer(&mut self) -> Result<f32> {
        let sr = [16_000i64];
        let sr_shape: Vec<i64> = if self.sr_is_scalar { vec![] } else { vec![1] };
        let outputs = self
            .session
            .run(ort::inputs![
                "input" => TensorRef::from_array_view(([1usize, CONTEXT + FRAME], &self.input[..]))?,
                "state" => TensorRef::from_array_view(([2usize, 1, 128], &self.state[..]))?,
                "sr" => TensorRef::from_array_view((sr_shape, &sr[..]))?,
            ])
            .map_err(|e| anyhow!("silero run: {e}"))?;
        let (_, prob) = outputs["output"].try_extract_tensor::<f32>()?;
        let prob = prob[0];
        let (_, state) = outputs["stateN"].try_extract_tensor::<f32>()?;
        self.state.copy_from_slice(state);
        self.context.copy_from_slice(&self.input[FRAME..]);
        Ok(prob)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VadConfig {
    /// Probability above which a frame counts as speech.
    pub threshold: f32,
    /// Lower exit threshold (hysteresis) so a segment is not split on every
    /// slightly quieter syllable.
    pub neg_threshold: f32,
    /// Silence needed before a segment is closed. This is the main knob for
    /// "how fast does the final text appear" vs. "does a breathing pause end
    /// my sentence".
    pub min_silence_ms: u32,
    /// Audio kept before the detected start and after the detected end;
    /// Silero fires a little late, and cut-off consonants hurt WER.
    pub speech_pad_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self { threshold: 0.5, neg_threshold: 0.35, min_silence_ms: 600, speech_pad_ms: 200 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VadEvent {
    /// `start` already includes the padding.
    SpeechStart { start: usize },
    /// `end` is the padded end of speech; `detected_at` is the sample at
    /// which the silence timeout fired (always later than `end`).
    SpeechEnd { end: usize, detected_at: usize },
}

/// Same logic as Silero's reference `VADIterator`, in samples.
pub struct VadSegmenter {
    cfg: VadConfig,
    triggered: bool,
    temp_end: usize,
}

const SR_PER_MS: usize = 16;

impl VadSegmenter {
    pub fn new(cfg: VadConfig) -> Self {
        Self { cfg, triggered: false, temp_end: 0 }
    }

    pub fn in_speech(&self) -> bool {
        self.triggered
    }

    pub fn update(&mut self, frame_end: usize, prob: f32) -> Option<VadEvent> {
        let pad = self.cfg.speech_pad_ms as usize * SR_PER_MS;
        if prob >= self.cfg.threshold && self.temp_end != 0 {
            self.temp_end = 0;
        }
        if prob >= self.cfg.threshold && !self.triggered {
            self.triggered = true;
            let start = frame_end.saturating_sub(FRAME + pad);
            return Some(VadEvent::SpeechStart { start });
        }
        if prob < self.cfg.neg_threshold && self.triggered {
            if self.temp_end == 0 {
                self.temp_end = frame_end;
            }
            if frame_end - self.temp_end >= self.cfg.min_silence_ms as usize * SR_PER_MS {
                let end = (self.temp_end + pad).saturating_sub(FRAME);
                self.temp_end = 0;
                self.triggered = false;
                return Some(VadEvent::SpeechEnd { end, detected_at: frame_end });
            }
        }
        None
    }
}
