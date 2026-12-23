//! The dictation state machine, free of threads and wall clocks so it can be
//! driven deterministically in tests. All positions are absolute sample
//! indices (16 kHz) since the start of the session; all decisions run on
//! this audio clock, so a slow decode delays results but never changes them.

use std::collections::VecDeque;

use super::{DictationSettings, Mode};
use crate::engine::{SAMPLE_RATE, SpeechEngine};
use crate::error::SpeechError;
use crate::vad::{VadConfig, VadEvent, VadSegmenter, VoiceDetector};

pub(crate) fn ms_to_samples(ms: u32) -> usize {
    ms as usize * SAMPLE_RATE / 1000
}

pub(crate) fn samples_to_ms(samples: usize) -> u32 {
    (samples * 1000 / SAMPLE_RATE) as u32
}

/// What the core reports; the threaded wrapper adds wall-clock timings.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Out {
    SpeechStarted,
    Partial {
        text: String,
        transcript: String,
    },
    Final {
        text: String,
        transcript: String,
        audio_ms: u32,
        decode_ms: u32,
        /// Unpadded end of speech when the VAD closed the segment; `None`
        /// for forced splits and for user stops.
        speech_end: Option<usize>,
        /// The decoded stretch of audio, padding included.
        start: usize,
        end: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum End {
    ReadyToSend(String),
    NoSpeech,
}

#[derive(Debug)]
struct Open {
    start: usize,
    /// Unpadded start, for the minimum-length check.
    speech_start: usize,
    /// Per-frame probabilities since `start`; used to find a pause when the
    /// segment gets too long.
    probs: Vec<(usize, f32)>,
}

#[derive(Debug, Clone, Copy)]
struct Closed {
    start: usize,
    end: usize,
    speech_end: Option<usize>,
}

/// Session audio with old samples trimmed away.
#[derive(Debug, Default)]
struct AudioBuf {
    base: usize,
    data: Vec<f32>,
}

impl AudioBuf {
    fn end(&self) -> usize {
        self.base + self.data.len()
    }

    fn slice(&self, start: usize, end: usize) -> &[f32] {
        let s = start.clamp(self.base, self.end()) - self.base;
        let e = end.clamp(self.base, self.end()) - self.base;
        &self.data[s..e.max(s)]
    }

    fn trim_before(&mut self, pos: usize) {
        if pos > self.base {
            let n = (pos - self.base).min(self.data.len());
            self.data.drain(..n);
            self.base += n;
        }
    }
}

/// Trimming moves the buffer, so only do it once this much is unused.
const TRIM_SLACK: usize = 10 * SAMPLE_RATE;

pub(crate) struct Core {
    s: DictationSettings,
    seg: VadSegmenter,
    frame: usize,
    audio: AudioBuf,
    probs: Vec<(usize, f32)>,
    open: Option<Open>,
    pending: VecDeque<Closed>,
    finals: Vec<String>,
    /// Unpadded end of the last speech, closed or dropped.
    last_speech_end: Option<usize>,
    next_partial_at: usize,
}

impl Core {
    pub fn new(s: DictationSettings, frame_len: usize) -> Self {
        let vad = VadConfig {
            threshold: s.vad_threshold,
            neg_threshold: s.vad_neg_threshold,
            min_silence_ms: match s.mode {
                Mode::Continuous => Some(s.segment_silence_ms),
                Mode::PushToTalk => None,
            },
            speech_pad_ms: s.speech_pad_ms,
        };
        Self {
            seg: VadSegmenter::new(vad, frame_len),
            frame: frame_len,
            s,
            audio: AudioBuf::default(),
            probs: Vec::with_capacity(8),
            open: None,
            pending: VecDeque::new(),
            finals: Vec::new(),
            last_speech_end: None,
            next_partial_at: 0,
        }
    }

    /// Switches a push-to-talk session to continuous mode: from now on a
    /// pause ends segments and the session, as if it had started that way.
    pub fn continue_hands_free(&mut self) {
        if self.s.mode == Mode::Continuous {
            return;
        }
        self.s.mode = Mode::Continuous;
        self.seg.set_min_silence(Some(self.s.segment_silence_ms));
    }

    /// Samples received so far.
    pub fn position(&self) -> usize {
        self.audio.end()
    }

    /// Closed segments wait for the engine.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn transcript(&self) -> String {
        self.finals.join(" ")
    }

    /// VAD and segmentation only; cheap enough to run while the engine loads.
    pub fn push_audio(
        &mut self,
        chunk: &[f32],
        vad: &mut dyn VoiceDetector,
        out: &mut Vec<Out>,
    ) -> Result<(), SpeechError> {
        self.audio.data.extend_from_slice(chunk);
        self.probs.clear();
        vad.push(chunk, &mut self.probs)?;
        let probs = std::mem::take(&mut self.probs);
        for &(frame_end, p) in &probs {
            self.on_frame(frame_end, p, out);
        }
        self.probs = probs;
        self.trim();
        Ok(())
    }

    fn on_frame(&mut self, frame_end: usize, prob: f32, out: &mut Vec<Out>) {
        if let Some(open) = self.open.as_mut() {
            open.probs.push((frame_end, prob));
        }
        match self.seg.update(frame_end, prob) {
            Some(VadEvent::SpeechStart { start }) => {
                let pad = ms_to_samples(self.s.speech_pad_ms);
                self.open = Some(Open {
                    start,
                    speech_start: (start + pad).min(frame_end.saturating_sub(self.frame)),
                    probs: vec![(frame_end, prob)],
                });
                self.next_partial_at = start + ms_to_samples(self.s.first_partial_ms);
                out.push(Out::SpeechStarted);
            }
            Some(VadEvent::SpeechEnd { end, speech_end }) => {
                if let Some(open) = self.open.take() {
                    self.last_speech_end = Some(speech_end);
                    let long_enough = speech_end.saturating_sub(open.speech_start)
                        >= ms_to_samples(self.s.min_speech_ms);
                    if long_enough {
                        self.pending.push_back(Closed {
                            start: open.start,
                            end,
                            speech_end: Some(speech_end),
                        });
                    }
                }
            }
            None => {}
        }
        self.split_if_too_long(frame_end);
    }

    /// Whisper loops and Parakeet's memory grows on very long inputs, so a
    /// segment never exceeds `max_segment_ms`. It is cut in the middle of the
    /// longest pause in its second half (a pause too short to close the
    /// segment), else at the least speech-like frame.
    fn split_if_too_long(&mut self, frame_end: usize) {
        let max = ms_to_samples(self.s.max_segment_ms);
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if max == 0 || frame_end.saturating_sub(open.start) < max {
            return;
        }
        let from = open.start + max / 2;
        let tail: Vec<(usize, f32)> = open
            .probs
            .iter()
            .copied()
            .filter(|(end, _)| *end > from)
            .collect();
        let cut = longest_pause(&tail, self.s.vad_neg_threshold, self.frame)
            .or_else(|| {
                tail.iter()
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|&(end, _)| end - self.frame / 2)
            })
            .unwrap_or(frame_end);
        let cut = cut.max(open.start + 1);
        self.pending.push_back(Closed {
            start: open.start,
            end: cut,
            speech_end: None,
        });
        open.probs.retain(|(end, _)| *end > cut);
        open.start = cut;
        open.speech_start = cut;
        self.next_partial_at = cut + ms_to_samples(self.s.first_partial_ms);
    }

    fn trim(&mut self) {
        let keep_from = self
            .pending
            .front()
            .map(|c| c.start)
            .or(self.open.as_ref().map(|o| o.start))
            .unwrap_or_else(|| {
                self.position()
                    .saturating_sub(ms_to_samples(self.s.speech_pad_ms) + 2 * self.frame)
            });
        if keep_from > self.audio.base + TRIM_SLACK {
            self.audio.trim_before(keep_from);
        }
    }

    /// Finals, then a partial if one is due.
    #[cfg(test)]
    pub fn decode(
        &mut self,
        engine: &mut dyn SpeechEngine,
        now_ms: &dyn Fn() -> f64,
        out: &mut Vec<Out>,
    ) -> Result<(), SpeechError> {
        self.decode_finals(engine, now_ms, out)?;
        self.decode_partial(engine, out)
    }

    /// Decodes closed segments. `now_ms` measures decode time.
    pub fn decode_finals(
        &mut self,
        engine: &mut dyn SpeechEngine,
        now_ms: &dyn Fn() -> f64,
        out: &mut Vec<Out>,
    ) -> Result<(), SpeechError> {
        while let Some(c) = self.pending.pop_front() {
            let t = now_ms();
            let text = engine.transcribe(self.audio.slice(c.start, c.end))?.text;
            let decode_ms = (now_ms() - t).max(0.0) as u32;
            if !text.is_empty() {
                self.finals.push(text.clone());
                out.push(Out::Final {
                    text,
                    transcript: self.transcript(),
                    audio_ms: samples_to_ms(c.end - c.start),
                    decode_ms,
                    speech_end: c.speech_end,
                    start: c.start,
                    end: c.end,
                });
            }
        }
        Ok(())
    }

    /// Re-decodes the open segment for the live preview if one is due.
    pub fn decode_partial(
        &mut self,
        engine: &mut dyn SpeechEngine,
        out: &mut Vec<Out>,
    ) -> Result<(), SpeechError> {
        let pos = self.position();
        let Some(open) = self.open.as_ref() else {
            return Ok(());
        };
        if !self.s.partials || pos < self.next_partial_at {
            return Ok(());
        }
        let text = engine
            .transcribe_partial(self.audio.slice(open.start, pos))?
            .text;
        self.next_partial_at = pos + ms_to_samples(self.s.partial_interval_ms);
        if !text.is_empty() {
            let transcript = if self.finals.is_empty() {
                text.clone()
            } else {
                format!("{} {text}", self.transcript())
            };
            out.push(Out::Partial { text, transcript });
        }
        Ok(())
    }

    /// Ends the session automatically once enough silence followed the
    /// speech. Only meaningful in continuous mode.
    pub fn poll_end(&self) -> Option<End> {
        if self.s.mode != Mode::Continuous || self.open.is_some() || !self.pending.is_empty() {
            return None;
        }
        let pos = self.position();
        let quiet_since = self.last_speech_end.unwrap_or(0);
        if !self.finals.is_empty() {
            return (pos >= quiet_since + ms_to_samples(self.s.send_silence_ms))
                .then(|| End::ReadyToSend(self.transcript()));
        }
        let timeout = ms_to_samples(self.s.no_speech_timeout_ms);
        (timeout > 0 && pos >= quiet_since + timeout).then_some(End::NoSpeech)
    }

    /// The user ended the session (key released or pressed again): the open
    /// segment closes at the current position, no silence timeout.
    pub fn stop(&mut self) {
        if let Some(open) = self.open.take() {
            let end = self.position();
            if end > open.start {
                self.pending.push_back(Closed {
                    start: open.start,
                    end,
                    speech_end: None,
                });
            }
        }
    }

    /// After [`Core::stop`] and a final [`Core::decode`].
    pub fn finish(&self) -> End {
        if self.finals.is_empty() {
            End::NoSpeech
        } else {
            End::ReadyToSend(self.transcript())
        }
    }
}

/// Middle of the longest run of frames below `quiet`, as a sample position.
fn longest_pause(frames: &[(usize, f32)], quiet: f32, frame_len: usize) -> Option<usize> {
    let mut best: Option<(usize, usize, usize)> = None; // (frames, first_end, last_end)
    let mut run: Option<(usize, usize, usize)> = None;
    for &(end, p) in frames {
        if p < quiet {
            let r = match run {
                Some((n, first, _)) => (n + 1, first, end),
                None => (1, end, end),
            };
            if best.is_none_or(|b| r.0 > b.0) {
                best = Some(r);
            }
            run = Some(r);
        } else {
            run = None;
        }
    }
    best.map(|(_, first_end, last_end)| (first_end - frame_len + last_end) / 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Transcript;

    /// Speech probability from the chunk's loudness: deterministic and
    /// model-free.
    struct EnergyVad {
        pending: Vec<f32>,
        processed: usize,
    }

    const FRAME: usize = 512;

    impl EnergyVad {
        fn new() -> Self {
            Self {
                pending: Vec::new(),
                processed: 0,
            }
        }
    }

    impl VoiceDetector for EnergyVad {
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
                let loud = frame.iter().map(|x| x.abs()).sum::<f32>() / FRAME as f32;
                self.processed += FRAME;
                out.push((self.processed, (loud * 2.0).min(1.0)));
            }
            Ok(())
        }

        fn reset(&mut self) {
            self.pending.clear();
            self.processed = 0;
        }
    }

    /// "Recognises" the length of its input, so tests can see which audio
    /// range was decoded.
    #[derive(Default)]
    struct LengthEngine {
        finals: Vec<usize>,
        partials: Vec<usize>,
    }

    impl SpeechEngine for LengthEngine {
        fn name(&self) -> String {
            "length".into()
        }

        fn transcribe(&mut self, pcm: &[f32]) -> Result<Transcript, SpeechError> {
            self.finals.push(pcm.len());
            Ok(Transcript {
                text: format!("f{}", pcm.len() * 1000 / SAMPLE_RATE),
            })
        }

        fn transcribe_partial(&mut self, pcm: &[f32]) -> Result<Transcript, SpeechError> {
            self.partials.push(pcm.len());
            Ok(Transcript {
                text: format!("p{}", pcm.len() * 1000 / SAMPLE_RATE),
            })
        }
    }

    fn tone(ms: u32) -> Vec<f32> {
        vec![0.8; ms_to_samples(ms)]
    }

    fn quiet(ms: u32) -> Vec<f32> {
        vec![0.0; ms_to_samples(ms)]
    }

    struct Run {
        outs: Vec<Out>,
        end: Option<End>,
        engine: LengthEngine,
    }

    /// Feeds 10 ms chunks; `engine_from_ms` simulates a late engine load.
    fn drive(
        settings: DictationSettings,
        audio: &[f32],
        engine_from_ms: u32,
        stop_at_end: bool,
    ) -> Run {
        let mut core = Core::new(settings, FRAME);
        let mut vad = EnergyVad::new();
        let mut engine = LengthEngine::default();
        let mut outs = Vec::new();
        let now = || 0.0;
        for chunk in audio.chunks(160) {
            core.push_audio(chunk, &mut vad, &mut outs).unwrap();
            if core.position() >= ms_to_samples(engine_from_ms) {
                core.decode(&mut engine, &now, &mut outs).unwrap();
                if let Some(end) = core.poll_end() {
                    return Run {
                        outs,
                        end: Some(end),
                        engine,
                    };
                }
            }
        }
        if stop_at_end {
            core.stop();
            core.decode(&mut engine, &now, &mut outs).unwrap();
            let end = core.finish();
            return Run {
                outs,
                end: Some(end),
                engine,
            };
        }
        Run {
            outs,
            end: None,
            engine,
        }
    }

    fn finals(outs: &[Out]) -> Vec<String> {
        outs.iter()
            .filter_map(|o| match o {
                Out::Final { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn partial_count(outs: &[Out]) -> usize {
        outs.iter()
            .filter(|o| matches!(o, Out::Partial { .. }))
            .count()
    }

    #[test]
    fn two_segments_then_ready_to_send() {
        let mut audio = quiet(500);
        audio.extend(tone(2000));
        audio.extend(quiet(900)); // closes the segment (600 ms) but does not send (1200 ms)
        audio.extend(tone(1500));
        audio.extend(quiet(3000));
        let run = drive(DictationSettings::default(), &audio, 0, false);
        let f = finals(&run.outs);
        assert_eq!(f.len(), 2, "{:?}", run.outs);
        let Some(End::ReadyToSend(text)) = run.end else {
            panic!("{:?}", run.end)
        };
        assert_eq!(text, f.join(" "));
        // Segment 1 is ~2 s of speech plus up to 200 ms padding each side.
        let first_ms: u32 = f[0][1..].parse().unwrap();
        assert!((2000..=2500).contains(&first_ms), "{first_ms}");
        // Partials every 500 ms after the first second.
        assert!(partial_count(&run.outs) >= 3, "{:?}", run.outs);
    }

    #[test]
    fn ready_to_send_waits_for_send_silence() {
        let mut audio = quiet(300);
        audio.extend(tone(1000));
        audio.extend(quiet(5000));
        let mut core = Core::new(DictationSettings::default(), FRAME);
        let mut vad = EnergyVad::new();
        let mut engine = LengthEngine::default();
        let mut outs = Vec::new();
        let mut sent_at = None;
        for chunk in audio.chunks(160) {
            core.push_audio(chunk, &mut vad, &mut outs).unwrap();
            core.decode(&mut engine, &|| 0.0, &mut outs).unwrap();
            if core.poll_end().is_some() {
                sent_at = Some(core.position());
                break;
            }
        }
        let silence_ms = (sent_at.unwrap() * 1000 / SAMPLE_RATE) as i64 - 1300;
        // 1200 ms after the speech ended, within one VAD frame.
        assert!((1200..=1200 + 64).contains(&silence_ms), "{silence_ms}");
    }

    #[test]
    fn audio_before_engine_load_is_not_lost() {
        let mut audio = quiet(200);
        audio.extend(tone(800));
        audio.extend(quiet(2000));
        // Engine arrives after the speech has already ended.
        let run = drive(DictationSettings::default(), &audio, 1800, false);
        assert_eq!(finals(&run.outs).len(), 1);
        assert!(matches!(run.end, Some(End::ReadyToSend(_))));
    }

    #[test]
    fn short_clicks_are_dropped_and_silence_times_out() {
        let mut audio = quiet(300);
        audio.extend(tone(100));
        audio.extend(quiet(9000));
        let run = drive(DictationSettings::default(), &audio, 0, false);
        assert!(finals(&run.outs).is_empty());
        assert_eq!(run.end, Some(End::NoSpeech));
        assert!(run.engine.finals.is_empty());
    }

    #[test]
    fn long_segment_is_split_at_a_pause() {
        let s = DictationSettings {
            max_segment_ms: 10_000,
            ..DictationSettings::default()
        };
        // Continuous speech with a short dip (below the 600 ms close time)
        // at 7 s; the split should land there instead of at 10 s.
        let mut audio = tone(7000);
        audio.extend(quiet(300));
        audio.extend(tone(6000));
        audio.extend(quiet(2000));
        let run = drive(s, &audio, 0, false);
        let f = finals(&run.outs);
        assert_eq!(f.len(), 2, "{f:?}");
        let first_ms: u32 = f[0][1..].parse().unwrap();
        assert!((7000..=7300).contains(&first_ms), "split at {first_ms} ms");
        assert!(
            run.engine
                .finals
                .iter()
                .all(|&n| n <= ms_to_samples(10_000))
        );
    }

    #[test]
    fn push_to_talk_transcribes_whole_clip_on_stop() {
        let s = DictationSettings {
            mode: Mode::PushToTalk,
            ..DictationSettings::default()
        };
        let mut audio = quiet(400);
        audio.extend(tone(1500));
        audio.extend(quiet(2000)); // would close a segment in continuous mode
        audio.extend(tone(1000));
        let run = drive(s, &audio, 0, true);
        let f = finals(&run.outs);
        assert_eq!(f.len(), 1, "{f:?}");
        let ms: u32 = f[0][1..].parse().unwrap();
        // From the first speech (minus padding) to the end of the clip.
        assert!((4500..=4800).contains(&ms), "{ms}");
        assert!(matches!(run.end, Some(End::ReadyToSend(_))));
    }

    #[test]
    fn push_to_talk_without_speech_reports_no_speech() {
        let s = DictationSettings {
            mode: Mode::PushToTalk,
            ..DictationSettings::default()
        };
        let run = drive(s, &quiet(2000), 0, true);
        assert_eq!(run.end, Some(End::NoSpeech));
        assert!(run.engine.finals.is_empty());
    }

    #[test]
    fn push_to_talk_can_continue_hands_free() {
        let s = DictationSettings {
            mode: Mode::PushToTalk,
            ..DictationSettings::default()
        };
        let mut core = Core::new(s, FRAME);
        let mut vad = EnergyVad::new();
        let mut engine = LengthEngine::default();
        let mut outs = Vec::new();
        let mut audio = quiet(300);
        let switch_at = ms_to_samples(300);
        audio.extend(tone(1000));
        audio.extend(quiet(3000));
        let mut end = None;
        for chunk in audio.chunks(160) {
            core.push_audio(chunk, &mut vad, &mut outs).unwrap();
            if core.position() >= switch_at {
                core.continue_hands_free();
            }
            core.decode(&mut engine, &|| 0.0, &mut outs).unwrap();
            if let Some(e) = core.poll_end() {
                end = Some((e, core.position()));
                break;
            }
        }
        let (end, at) = end.expect("the pause ends the session without a stop");
        assert!(matches!(end, End::ReadyToSend(_)));
        assert_eq!(finals(&outs).len(), 1);
        // Speech ended at 1300 ms; the session ends after the send pause.
        let ms = at * 1000 / SAMPLE_RATE;
        assert!((2400..=2700).contains(&ms), "{ms}");
    }

    #[test]
    fn stop_in_continuous_mode_finalises_immediately() {
        let mut audio = quiet(300);
        audio.extend(tone(1200));
        let run = drive(DictationSettings::default(), &audio, 0, true);
        assert_eq!(finals(&run.outs).len(), 1);
        assert!(matches!(run.end, Some(End::ReadyToSend(_))));
    }

    #[test]
    fn partials_can_be_disabled_and_carry_the_transcript() {
        let mut audio = quiet(300);
        audio.extend(tone(1500));
        audio.extend(quiet(800));
        audio.extend(tone(2500));
        audio.extend(quiet(2000));
        let off = DictationSettings {
            partials: false,
            ..DictationSettings::default()
        };
        assert_eq!(partial_count(&drive(off, &audio, 0, false).outs), 0);

        let run = drive(DictationSettings::default(), &audio, 0, false);
        let after_first: Vec<&Out> = run
            .outs
            .iter()
            .skip_while(|o| !matches!(o, Out::Final { .. }))
            .filter(|o| matches!(o, Out::Partial { .. }))
            .collect();
        let Some(Out::Partial { text, transcript }) = after_first.first() else {
            panic!("{:?}", run.outs)
        };
        assert!(
            transcript.starts_with('f') && transcript.ends_with(text.as_str()),
            "{transcript}"
        );
    }

    #[test]
    fn old_audio_is_trimmed() {
        let mut core = Core::new(
            DictationSettings {
                no_speech_timeout_ms: 0,
                ..DictationSettings::default()
            },
            FRAME,
        );
        let mut vad = EnergyVad::new();
        let mut outs = Vec::new();
        for chunk in quiet(30_000).chunks(160) {
            core.push_audio(chunk, &mut vad, &mut outs).unwrap();
        }
        assert!(
            core.audio.data.len() <= TRIM_SLACK + ms_to_samples(1000),
            "{}",
            core.audio.data.len()
        );
        assert_eq!(core.position(), ms_to_samples(30_000));
    }
}
