//! A recording of the wake word becomes a template: the voice activity detector
//! finds where the phrase is, the feature front end turns it into embeddings, and
//! those from just after its start to just after its end are kept.

use emberwick_speech::vad::{SILERO_FRAME, VoiceDetector};

use super::features::{CHUNK, DIM, Features, Stream};

const RATE: usize = 16_000;
/// The embedding of a chunk describes the ~0.76 s before it, and the front end starts
/// from a neutral state: this much audio before the phrase makes the first embeddings
/// describe the room, not the start state.
const LEAD_IN: usize = RATE;
/// Template = embeddings whose chunk ends in [speech start + 0.2 s, speech end + 0.3 s]
/// (the spike's best window; up to +0.1 s only loses recall on short words).
const FROM: usize = RATE / 5;
const TO: usize = RATE * 3 / 10;
const MIN_SPEECH_MS: u64 = 300;
const MAX_SPEECH_MS: u64 = 3_500;
const ON: f32 = 0.5;
const OFF: f32 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// No speech found at all.
    NoSpeech,
    TooShort,
    /// Longer than a wake word: probably a sentence or two phrases.
    TooLong,
}

impl Problem {
    pub fn id(self) -> &'static str {
        match self {
            Problem::NoSpeech => "no_speech",
            Problem::TooShort => "too_short",
            Problem::TooLong => "too_long",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warning {
    /// The level reached full scale: the recording is distorted.
    Clipped,
    /// Very quiet: the phrase was said far from the microphone or the input level is low.
    Quiet,
    /// It sounds unlike the other takes.
    Different,
}

impl Warning {
    pub fn id(self) -> &'static str {
        match self {
            Warning::Clipped => "clipped",
            Warning::Quiet => "quiet",
            Warning::Different => "different",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Take {
    /// Raw embeddings (not yet normalised), stored as they are.
    pub raw: Vec<[f32; DIM]>,
    /// The first embedding whose chunk ends at or after the end of speech: where the
    /// phrase is over (the detector hands out audio from there on).
    pub end_frame: usize,
    pub speech_ms: u64,
    pub warnings: Vec<Warning>,
}

/// Where the phrase is in `pcm`, in samples: from the first frame the detector calls
/// speech to the last one above its lower threshold.
pub fn speech_span(
    vad: &mut dyn VoiceDetector,
    pcm: &[f32],
) -> Result<Option<(usize, usize)>, String> {
    vad.reset();
    let mut probs = Vec::with_capacity(pcm.len() / SILERO_FRAME + 1);
    vad.push(pcm, &mut probs).map_err(|e| e.to_string())?;
    let frame = vad.frame_len();
    let Some(first) = probs.iter().position(|(_, p)| *p >= ON) else {
        return Ok(None);
    };
    let last = probs
        .iter()
        .rposition(|(_, p)| *p >= OFF)
        .unwrap_or(first)
        .max(first);
    let start = probs[first].0.saturating_sub(frame);
    let end = probs[last].0;
    Ok(Some((start, end)))
}

fn rms(s: &[f32]) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
}

/// Builds the template of one recording.
pub fn take(
    features: &mut Features,
    vad: &mut dyn VoiceDetector,
    pcm: &[f32],
) -> Result<Result<Take, Problem>, String> {
    let Some((start, end)) = speech_span(vad, pcm)? else {
        return Ok(Err(Problem::NoSpeech));
    };
    let speech_ms = ((end - start) * 1000 / RATE) as u64;
    if speech_ms < MIN_SPEECH_MS {
        return Ok(Err(Problem::TooShort));
    }
    if speech_ms > MAX_SPEECH_MS {
        return Ok(Err(Problem::TooLong));
    }
    let mut warnings = Vec::new();
    let peak = pcm[start..end].iter().fold(0f32, |m, s| m.max(s.abs()));
    if peak >= 0.99 {
        warnings.push(Warning::Clipped);
    }
    // Close-up speech is around -20 dBFS RMS; -42 dBFS is a whisper or a far microphone.
    if rms(&pcm[start..end]) < 0.008 {
        warnings.push(Warning::Quiet);
    }
    // Pad with noise at the recording's own background level where it is too short
    // before or after the phrase.
    let floor = rms(&pcm[..start.min(pcm.len())]).clamp(1e-4, 0.01);
    let mut seed = 0x5eed_u32;
    let mut noise = |n: usize| -> Vec<f32> {
        emberwick_speech::wav::comfort_noise(n, &mut seed)
            .into_iter()
            // comfort_noise has an RMS of ~0.0012.
            .map(|s| s * floor / 0.0012)
            .collect()
    };
    let pad_front = LEAD_IN.saturating_sub(start);
    let need_end = end + TO + CHUNK;
    let pad_back = need_end.saturating_sub(pcm.len());
    let mut audio = noise(pad_front);
    audio.extend_from_slice(pcm);
    audio.extend(noise(pad_back));
    let (start, end) = (start + pad_front, end + pad_front);

    let mut stream = Stream::new();
    let mut raw = Vec::new();
    let mut end_frame = None;
    let mut k = 0usize;
    stream.push(features, &audio, |e| {
        k += 1;
        let chunk_end = k * CHUNK;
        if chunk_end >= start + FROM && chunk_end <= end + TO {
            if chunk_end >= end && end_frame.is_none() {
                end_frame = Some(raw.len());
            }
            raw.push(*e);
        }
    })?;
    if raw.is_empty() {
        return Ok(Err(Problem::TooShort));
    }
    Ok(Ok(Take {
        end_frame: end_frame.unwrap_or(raw.len() - 1),
        raw,
        speech_ms,
        warnings,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_speech::SpeechError;

    /// Says "speech" for frames whose samples are loud.
    struct Loud(usize);

    impl VoiceDetector for Loud {
        fn frame_len(&self) -> usize {
            SILERO_FRAME
        }
        fn push(
            &mut self,
            samples: &[f32],
            out: &mut Vec<(usize, f32)>,
        ) -> Result<(), SpeechError> {
            for f in samples.as_chunks::<SILERO_FRAME>().0 {
                self.0 += SILERO_FRAME;
                out.push((self.0, if rms(f) > 0.05 { 0.9 } else { 0.1 }));
            }
            Ok(())
        }
        fn reset(&mut self) {
            self.0 = 0;
        }
    }

    #[test]
    fn the_span_runs_from_the_first_to_the_last_speech_frame() {
        let mut pcm = vec![0.0f32; RATE];
        pcm.extend(vec![0.3f32; RATE / 2]);
        pcm.extend(vec![0.0f32; RATE]);
        let (a, b) = speech_span(&mut Loud(0), &pcm).unwrap().unwrap();
        assert!(a <= RATE && RATE - a <= SILERO_FRAME, "{a}");
        assert!(b >= RATE * 3 / 2 && b - RATE * 3 / 2 <= SILERO_FRAME, "{b}");
        assert!(
            speech_span(&mut Loud(0), &vec![0.0; RATE])
                .unwrap()
                .is_none()
        );
    }
}
