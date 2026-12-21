//! VAD + ASR in (near) real time: the piece the assistant pill will run.
//!
//! Every captured chunk goes through Silero VAD. While a speech segment is
//! open, the growing segment is re-decoded every `partial_interval_ms` for the
//! live preview. When the VAD has seen `min_silence_ms` of silence, the
//! segment is decoded once more ("final") and that text is what gets sent.
//!
//! The loop runs on a *virtual clock* measured in audio samples: chunk N
//! "arrives" at N x chunk duration, and an ASR call that takes d ms keeps the
//! engine busy for d ms of that clock. This reproduces what a real-time run
//! would show (partials are skipped while the engine is busy, the final waits
//! for an in-flight partial) without having to sleep, and it makes the
//! latency numbers independent of how fast the file is fed.

use std::time::{Duration, Instant};

use anyhow::Result;

use crate::engine::{SpeechEngine, SAMPLE_RATE};
use crate::vad::{SileroVad, VadConfig, VadEvent, VadSegmenter};

#[derive(Debug, Clone, Copy)]
pub struct DictationConfig {
    pub vad: VadConfig,
    pub partial_interval_ms: u32,
    /// No partial before the segment is this long: half a second of audio
    /// yields one garbled word at best, and Whisper is prone to repetition
    /// loops on such short inputs.
    pub first_partial_ms: u32,
    /// Segments shorter than this are coughs/clicks and are dropped.
    pub min_speech_ms: u32,
}

impl Default for DictationConfig {
    fn default() -> Self {
        Self { vad: VadConfig::default(), partial_interval_ms: 500, first_partial_ms: 1000, min_speech_ms: 250 }
    }
}

#[derive(Debug, Clone)]
pub enum EventKind {
    SpeechStart,
    Partial { text: String, window_s: f64, decode_ms: f64 },
    Final {
        text: String,
        segment_s: f64,
        /// Silence the VAD had to observe before closing the segment.
        silence_wait_ms: f64,
        /// Time spent waiting for a partial decode that was still running.
        queue_ms: f64,
        decode_ms: f64,
        /// From the real end of speech until the final text is available.
        latency_ms: f64,
    },
}

#[derive(Debug, Clone)]
pub struct Event {
    /// Virtual clock (audio time) at which the event is available.
    pub at_ms: f64,
    pub kind: EventKind,
}

pub struct Dictation<'e> {
    engine: &'e mut dyn SpeechEngine,
    vad: SileroVad,
    seg: VadSegmenter,
    cfg: DictationConfig,
    /// All audio of this dictation session. One minute is 3.8 MB of f32,
    /// so keeping it is simpler than a ring buffer.
    audio: Vec<f32>,
    seg_start: Option<usize>,
    next_partial_at: usize,
    busy_until_ms: f64,
    pub vad_time: Duration,
    pub vad_frames: usize,
}

fn ms(samples: usize) -> f64 {
    samples as f64 * 1000.0 / SAMPLE_RATE as f64
}

impl<'e> Dictation<'e> {
    pub fn new(engine: &'e mut dyn SpeechEngine, mut vad: SileroVad, cfg: DictationConfig) -> Self {
        vad.reset();
        Self {
            engine,
            vad,
            seg: VadSegmenter::new(cfg.vad),
            cfg,
            audio: Vec::with_capacity(SAMPLE_RATE * 60),
            seg_start: None,
            next_partial_at: 0,
            busy_until_ms: 0.0,
            vad_time: Duration::ZERO,
            vad_frames: 0,
        }
    }

    pub fn push(&mut self, chunk: &[f32]) -> Result<Vec<Event>> {
        self.audio.extend_from_slice(chunk);
        let now = self.audio.len();
        let mut events = Vec::new();

        let t = Instant::now();
        let probs = self.vad.push(chunk)?;
        self.vad_time += t.elapsed();
        self.vad_frames += probs.len();

        for (frame_end, p) in probs {
            match self.seg.update(frame_end, p) {
                Some(VadEvent::SpeechStart { start }) => {
                    self.seg_start = Some(start);
                    self.next_partial_at = start + self.cfg.first_partial_ms as usize * SAMPLE_RATE / 1000;
                    events.push(Event { at_ms: ms(frame_end), kind: EventKind::SpeechStart });
                }
                Some(VadEvent::SpeechEnd { end, detected_at }) => {
                    let pad = self.cfg.vad.speech_pad_ms as usize * SAMPLE_RATE / 1000;
                    if let Some(ev) = self.finalize(end, end.saturating_sub(pad), detected_at)? {
                        events.push(ev);
                    }
                }
                None => {}
            }
        }

        if let Some(start) = self.seg_start {
            let now_ms = ms(now);
            if now >= self.next_partial_at && self.busy_until_ms <= now_ms {
                let t = Instant::now();
                let tr = self.engine.transcribe_partial(&self.audio[start..now])?;
                let d = t.elapsed().as_secs_f64() * 1000.0;
                self.busy_until_ms = now_ms + d;
                self.next_partial_at = now + self.interval_samples();
                events.push(Event {
                    at_ms: now_ms + d,
                    kind: EventKind::Partial { text: tr.text, window_s: ms(now - start) / 1000.0, decode_ms: d },
                });
            }
        }
        Ok(events)
    }

    /// Called when the user ends the session explicitly (key press): no
    /// silence timeout to wait for.
    pub fn finish(&mut self) -> Result<Option<Event>> {
        let now = self.audio.len();
        if self.seg_start.is_some() {
            return self.finalize(now, now, now);
        }
        Ok(None)
    }

    fn interval_samples(&self) -> usize {
        self.cfg.partial_interval_ms as usize * SAMPLE_RATE / 1000
    }

    fn finalize(&mut self, end: usize, speech_end: usize, detected_at: usize) -> Result<Option<Event>> {
        let Some(start) = self.seg_start.take() else { return Ok(None) };
        let end = end.min(self.audio.len());
        if end <= start || ms(end - start) < self.cfg.min_speech_ms as f64 {
            return Ok(None);
        }
        let detected_ms = ms(detected_at);
        // A real app would abort the running partial (whisper.cpp has an
        // abort callback); waiting for it is the conservative estimate.
        let start_ms = detected_ms.max(self.busy_until_ms);
        let t = Instant::now();
        let tr = self.engine.transcribe(&self.audio[start..end])?;
        let d = t.elapsed().as_secs_f64() * 1000.0;
        self.busy_until_ms = start_ms + d;
        Ok(Some(Event {
            at_ms: start_ms + d,
            kind: EventKind::Final {
                text: tr.text,
                segment_s: ms(end - start) / 1000.0,
                silence_wait_ms: detected_ms - ms(speech_end),
                queue_ms: start_ms - detected_ms,
                decode_ms: d,
                latency_ms: start_ms + d - ms(speech_end),
            },
        }))
    }
}
