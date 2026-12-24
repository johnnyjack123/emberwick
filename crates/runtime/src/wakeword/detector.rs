//! The live detector: Silero VAD gates the feature front end (it only runs while
//! someone speaks, plus 1.5 s before), and every new embedding goes through the
//! matcher of each listening subscription. Sample positions count from the start of
//! listening; the ring buffer keeps the last seconds for the pre-roll and for
//! `wakeword.take_audio`.

use std::collections::VecDeque;
use std::time::{Duration, SystemTime};

use emberwick_speech::vad::{SileroVad, VoiceDetector};

use super::features::{CHUNK, Features, Stream};
use super::matcher::{Matcher, Template, normalize};

pub const RATE: u64 = 16_000;
/// Audio before the gate opened that still reaches the front end: the start of the
/// phrase (Silero fires a little late) and the embedding's 0.76 s window.
const PREROLL: u64 = RATE * 3 / 2;
/// The gate closes after this long below the lower threshold.
const HANGOVER: usize = RATE as usize;
const GATE_ON: f32 = 0.5;
const GATE_OFF: f32 = 0.35;
/// One detection per subscription within this time.
const DEBOUNCE: u64 = 2 * RATE;
/// The template starts 0.2 s after the phrase does (see `enroll`).
const TEMPLATE_DELAY: u64 = RATE / 5;
/// Enough for 3 s before a detection and the 10 s `take_audio` may hand out after it.
pub const RING_SECONDS: u64 = 14;

pub struct Models {
    pub features: Features,
    pub vad: SileroVad,
}

/// The last [`RING_SECONDS`] of audio, as 16-bit samples, with the absolute position
/// and capture time of the newest one.
pub struct Ring {
    buf: VecDeque<i16>,
    end_pos: u64,
    end_time: SystemTime,
}

impl Default for Ring {
    fn default() -> Self {
        Self {
            buf: VecDeque::new(),
            end_pos: 0,
            end_time: SystemTime::UNIX_EPOCH,
        }
    }
}

impl Ring {
    pub fn clear(&mut self) {
        self.buf = VecDeque::new();
        self.end_pos = 0;
    }

    /// Continues after `end_pos` (positions keep counting across a pause).
    pub fn restart_at(&mut self, pos: u64) {
        self.buf = VecDeque::new();
        self.end_pos = pos;
    }

    pub fn push(&mut self, samples: &[f32], captured: SystemTime) {
        let cap = (RING_SECONDS * RATE) as usize;
        self.buf.extend(
            samples
                .iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32_767.0) as i16),
        );
        if self.buf.len() > cap {
            let n = self.buf.len() - cap;
            self.buf.drain(..n);
        }
        self.end_pos += samples.len() as u64;
        self.end_time = captured;
    }

    pub fn start_pos(&self) -> u64 {
        self.end_pos - self.buf.len() as u64
    }

    pub fn end_pos(&self) -> u64 {
        self.end_pos
    }

    /// Capture time of the sample at `pos`.
    pub fn time_of(&self, pos: u64) -> SystemTime {
        let back = self.end_pos.saturating_sub(pos);
        self.end_time - Duration::from_micros(back * 1_000_000 / RATE)
    }

    /// Samples in `[from, to)`, clipped to what is still there.
    pub fn range_i16(&self, from: u64, to: u64) -> (u64, Vec<i16>) {
        let from = from.max(self.start_pos());
        let to = to.min(self.end_pos).max(from);
        let a = (from - self.start_pos()) as usize;
        let b = (to - self.start_pos()) as usize;
        (from, self.buf.range(a..b).copied().collect())
    }

    fn range_f32(&self, from: u64, to: u64, out: &mut Vec<f32>) -> u64 {
        let from = from.max(self.start_pos());
        let to = to.min(self.end_pos).max(from);
        let a = (from - self.start_pos()) as usize;
        let b = (to - self.start_pos()) as usize;
        out.clear();
        out.extend(self.buf.range(a..b).map(|&s| s as f32 / 32_768.0));
        from
    }
}

/// What the detector found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    Detected {
        sub: u32,
        confidence: f32,
        word_start: u64,
        word_end: u64,
    },
    /// For test subscriptions: the score of every embedding while the gate is open.
    Score { sub: u32, confidence: f32, at: u64 },
}

struct Listening {
    sub: u32,
    matcher: Matcher,
    threshold: f32,
    test: bool,
    quiet_until: u64,
}

pub struct Detector {
    stream: Stream,
    open: bool,
    silence: usize,
    /// Absolute position up to which audio went to the front end.
    fed: u64,
    /// Where the front end was last reset; embedding `k` ends at `start + k * CHUNK`.
    start: u64,
    embeddings: u64,
    /// Absolute position of the VAD's sample 0.
    vad_base: u64,
    vad_pos: u64,
    probs: Vec<(usize, f32)>,
    scratch: Vec<f32>,
    subs: Vec<Listening>,
    /// Gate statistics: samples the front end saw, and how often it opened.
    pub open_samples: u64,
    pub openings: u64,
}

/// A subscription as the detector needs it.
pub struct SubSpec {
    pub id: u32,
    pub templates: Vec<Template>,
    pub threshold: f32,
    pub test: bool,
}

impl Detector {
    /// Starts at `pos` (the ring's end); `vad` is reset.
    pub fn new(vad: &mut SileroVad, pos: u64) -> Self {
        vad.reset();
        Self {
            stream: Stream::new(),
            open: false,
            silence: 0,
            fed: pos,
            start: pos,
            embeddings: 0,
            vad_base: pos,
            vad_pos: pos,
            probs: Vec::new(),
            scratch: Vec::new(),
            subs: Vec::new(),
            open_samples: 0,
            openings: 0,
        }
    }

    pub fn gate_open(&self) -> bool {
        self.open
    }

    /// Replaces the subscriptions; a subscription that stays keeps its debounce.
    pub fn set_subs(&mut self, specs: Vec<SubSpec>) {
        let old = std::mem::take(&mut self.subs);
        self.subs = specs
            .into_iter()
            .map(|s| Listening {
                quiet_until: old
                    .iter()
                    .find(|o| o.sub == s.id)
                    .map_or(0, |o| o.quiet_until),
                sub: s.id,
                matcher: Matcher::new(&s.templates),
                threshold: s.threshold,
                test: s.test,
            })
            .collect();
    }

    /// Runs on the audio the ring received since the last call. `vad_input` is that
    /// audio (the ring already holds it).
    pub fn process(
        &mut self,
        models: &mut Models,
        ring: &std::sync::Mutex<Ring>,
        vad_input: &[f32],
        out: &mut Vec<Event>,
    ) -> Result<(), String> {
        self.probs.clear();
        models
            .vad
            .push(vad_input, &mut self.probs)
            .map_err(|e| e.to_string())?;
        self.vad_pos += vad_input.len() as u64;
        let probs = std::mem::take(&mut self.probs);
        for &(end, p) in &probs {
            let at = self.vad_base + end as u64;
            if !self.open {
                if p >= GATE_ON {
                    self.open = true;
                    self.openings += 1;
                    self.silence = 0;
                    let from = at.saturating_sub(PREROLL);
                    let start = lock(ring).start_pos().max(from);
                    self.stream.reset();
                    self.subs.iter_mut().for_each(|s| s.matcher.reset());
                    self.start = start;
                    self.fed = start;
                    self.embeddings = 0;
                    self.feed(models, ring, at, out)?;
                }
                continue;
            }
            self.feed(models, ring, at, out)?;
            if p < GATE_OFF {
                self.silence += models.vad.frame_len();
                if self.silence >= HANGOVER {
                    self.open = false;
                }
            } else {
                self.silence = 0;
            }
        }
        self.probs = probs;
        if self.open {
            let to = self.vad_pos;
            self.feed(models, ring, to, out)?;
        }
        Ok(())
    }

    fn feed(
        &mut self,
        models: &mut Models,
        ring: &std::sync::Mutex<Ring>,
        to: u64,
        out: &mut Vec<Event>,
    ) -> Result<(), String> {
        if to <= self.fed {
            return Ok(());
        }
        let from = lock(ring).range_f32(self.fed, to, &mut self.scratch);
        if from > self.fed {
            // Older than the ring: cannot happen with a 14 s ring and a 1.5 s pre-roll.
            self.fed = from;
        }
        self.open_samples += self.scratch.len() as u64;
        self.fed = to;
        let scratch = std::mem::take(&mut self.scratch);
        let (start, subs, embeddings) = (self.start, &mut self.subs, &mut self.embeddings);
        let result = self.stream.push(&mut models.features, &scratch, |e| {
            *embeddings += 1;
            let k = *embeddings;
            let end = start + k * CHUNK as u64;
            let y = normalize(e);
            for s in subs.iter_mut() {
                let Some(score) = s.matcher.push(k, &y) else {
                    continue;
                };
                if s.test {
                    out.push(Event::Score {
                        sub: s.sub,
                        confidence: score.confidence,
                        at: end,
                    });
                }
                if score.confidence >= s.threshold && end >= s.quiet_until {
                    s.quiet_until = end + DEBOUNCE;
                    let path_start = start + score.start * CHUNK as u64;
                    out.push(Event::Detected {
                        sub: s.sub,
                        confidence: score.confidence,
                        word_start: path_start.saturating_sub(TEMPLATE_DELAY + CHUNK as u64),
                        word_end: end,
                    });
                }
            }
        });
        self.scratch = scratch;
        result
    }
}

fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_the_newest_seconds_and_knows_their_times() {
        let mut r = Ring::default();
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let second = vec![0.5f32; RATE as usize];
        for _ in 0..RING_SECONDS + 2 {
            r.push(&second, t);
        }
        assert_eq!(r.end_pos(), (RING_SECONDS + 2) * RATE);
        assert_eq!(r.start_pos(), 2 * RATE);
        assert_eq!(r.time_of(r.end_pos() - RATE), t - Duration::from_secs(1));
        let (from, pcm) = r.range_i16(0, 3 * RATE);
        assert_eq!(from, 2 * RATE);
        assert_eq!(pcm.len(), RATE as usize);
        assert_eq!(pcm[0], 16_383);
        r.restart_at(r.end_pos());
        assert_eq!(r.start_pos(), r.end_pos());
    }
}
