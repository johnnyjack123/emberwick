//! A whole text at once into one piece of audio (a WAV file for a runtime
//! client), without playback.

use std::io::Cursor;

use crate::engine::{Audio, Engine, TtsError, Voice};
use crate::normalize::Lang;
use crate::segment::Segmenter;
use crate::speaker::{GAP_MS, PieceVoice, Request};

/// One spoken piece of a rendered text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub text: String,
    pub lang: Lang,
    pub voice: String,
    pub start_ms: u64,
    pub duration_ms: u64,
}

pub struct Rendered {
    pub audio: Audio,
    /// Language and voice of the first piece (later pieces may switch, see [`Part`]).
    pub lang: Lang,
    pub voice: Voice,
    pub parts: Vec<Part>,
}

/// Linear interpolation to another sample rate: voices of different engines differ
/// (Windows 22.05 kHz, Pocket TTS 24 kHz) and a WAV file has one rate.
fn resample(samples: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || samples.is_empty() || from == 0 {
        return samples.to_vec();
    }
    let n = (samples.len() as u64 * to as u64 / from as u64) as usize;
    let step = from as f64 / to as f64;
    (0..n)
        .map(|i| {
            let x = i as f64 * step;
            let k = x as usize;
            let a = samples[k.min(samples.len() - 1)] as f64;
            let b = samples[(k + 1).min(samples.len() - 1)] as f64;
            (a + (b - a) * (x - k as f64)).round() as i16
        })
        .collect()
}

pub fn render(engine: &mut dyn Engine, text: &str, req: &Request) -> Result<Rendered, TtsError> {
    let mut seg = if req.plain {
        Segmenter::plain()
    } else {
        Segmenter::new()
    };
    let mut pieces = seg.push(text);
    pieces.extend(seg.finish());
    let mut choice = PieceVoice::new();
    let mut first: Option<(Lang, Voice)> = None;
    let mut audio = Audio::default();
    let mut parts = Vec::new();
    for piece in &pieces {
        let (lang, voice) = choice.next(engine, req, piece.source(), text)?;
        first.get_or_insert_with(|| (lang, voice.clone()));
        let Some(text) = piece.speakable(lang) else {
            continue;
        };
        let mut a = engine.synthesize(&text, &voice.id, req.prosody)?;
        if audio.rate == 0 {
            audio.rate = a.rate;
        } else if a.rate != audio.rate {
            a.samples = resample(&a.samples, a.rate, audio.rate);
            a.rate = audio.rate;
        }
        let start_ms = audio.duration_ms();
        let duration_ms = a.duration_ms();
        a.pad(GAP_MS);
        audio.samples.append(&mut a.samples);
        parts.push(Part {
            text,
            lang,
            voice: voice.id.clone(),
            start_ms,
            duration_ms,
        });
    }
    if audio.rate == 0 {
        audio.rate = 22_050;
    }
    let (lang, voice) = match first {
        Some(f) => f,
        None => choice.next(engine, req, "", text)?,
    };
    Ok(Rendered {
        audio,
        lang,
        voice,
        parts,
    })
}

/// 16-bit mono WAV file contents.
pub fn wav_bytes(audio: &Audio) -> Result<Vec<u8>, TtsError> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: audio.rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let bad = |e: hound::Error| TtsError::Output(format!("WAV: {e}"));
    let mut buf = Cursor::new(Vec::with_capacity(44 + audio.samples.len() * 2));
    let mut w = hound::WavWriter::new(&mut buf, spec).map_err(bad)?;
    {
        let mut i16s = w.get_i16_writer(audio.samples.len() as u32);
        for &s in &audio.samples {
            i16s.write_sample(s);
        }
        i16s.flush().map_err(bad)?;
    }
    w.finalize().map_err(bad)?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fake::FakeEngine;
    use crate::onecore::decode_wav;

    #[test]
    fn renders_markdown_into_one_wav() {
        let mut engine = FakeEngine {
            spoken: Default::default(),
            delay_ms: 0,
        };
        let r = render(
            &mut engine,
            "# Hello\n\nThis is the text. It has two sentences.",
            &Request::default(),
        )
        .unwrap();
        assert_eq!(r.lang, Lang::En);
        assert_eq!(r.voice.name, "Cleo");
        let texts: Vec<&str> = r.parts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            texts,
            ["Hello.", "This is the text.", "It has two sentences."]
        );
        assert_eq!(r.parts[1].start_ms, 6 + GAP_MS as u64);
        let wav = wav_bytes(&r.audio).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(decode_wav(&wav).unwrap(), r.audio);
    }

    #[test]
    fn each_sentence_gets_its_language() {
        let mut engine = FakeEngine {
            spoken: Default::default(),
            delay_ms: 0,
        };
        let req = Request {
            plain: true,
            ..Request::default()
        };
        let r = render(
            &mut engine,
            "Das ist der deutsche Teil. And this is the English part. Ok.",
            &req,
        )
        .unwrap();
        let langs: Vec<(Lang, &str)> = r.parts.iter().map(|p| (p.lang, p.voice.as_str())).collect();
        assert_eq!(
            langs,
            [
                (Lang::De, "fake:de-DE:Anna"),
                (Lang::En, "fake:en-US:Cleo"),
                (Lang::En, "fake:en-US:Cleo")
            ]
        );
        assert_eq!((r.lang, r.voice.name.as_str()), (Lang::De, "Anna"));
    }

    #[test]
    fn resampling_keeps_duration_and_shape() {
        let ramp: Vec<i16> = (0..2205).map(|i| i as i16).collect();
        let r = resample(&ramp, 22_050, 24_000);
        assert_eq!(r.len(), 2400);
        assert_eq!((r[0], r[2399]), (0, 2204));
        assert!(r.windows(2).all(|w| w[1] >= w[0]));
    }
}
