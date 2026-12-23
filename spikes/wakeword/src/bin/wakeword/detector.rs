//! Streaming detectors behind one interface, optionally behind a Silero VAD
//! gate, so `eval` and `cpu` measure exactly the same processing.

use std::collections::VecDeque;
use std::path::PathBuf;

use anyhow::Result;
use wakeword::kws::{KwsModel, KwsStream};
use wakeword::ortrt::SessionOpts;
use wakeword::oww::{Frontend, WakeWord};
use wakeword::vad::{FRAME, SileroVad};

use crate::{Args, models_dir, vad_model};

/// A score (openWakeWord: every 80 ms) or a detection (KWS: score 1.0),
/// stamped with the absolute sample position at which it became available.
#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub at: usize,
    pub score: f32,
}

pub trait Detector {
    /// `pos` is the absolute sample index of `samples[0]`.
    fn push(&mut self, samples: &[f32], pos: usize, out: &mut Vec<Hit>) -> Result<()>;
    fn name(&self) -> String;
    /// VAD gate: (samples passed to the detector, number of openings).
    fn gate(&self) -> Option<(usize, usize)> {
        None
    }
}

pub struct OwwDet {
    fe: Frontend,
    word: WakeWord,
    chunks: usize,
}

impl OwwDet {
    pub fn new(args: &Args) -> Result<Self> {
        let dir = models_dir().join("oww");
        let word = args.get("word").unwrap_or("hey_jarvis_v0.1.onnx");
        let path = if PathBuf::from(word).is_absolute() { PathBuf::from(word) } else { dir.join(word) };
        Ok(Self { fe: Frontend::new(&dir, SessionOpts::default())?, word: WakeWord::new(&path, SessionOpts::default())?, chunks: 0 })
    }
}

impl Detector for OwwDet {
    fn push(&mut self, samples: &[f32], pos: usize, out: &mut Vec<Hit>) -> Result<()> {
        // After a VAD gap the position jumps forward; the pending remainder
        // (< 80 ms) from before the gap is simply carried along.
        let (word, chunks) = (&mut self.word, &mut self.chunks);
        let mut fed = 0usize;
        // Feed in 1280-sample steps so each chunk gets its exact position.
        for piece in samples.chunks(1280) {
            fed += piece.len();
            let at = pos + fed;
            self.fe.push(piece, |fe| {
                let s = word.score(fe)?;
                // The reference zeroes the first 5 predictions while buffers fill.
                let s = if *chunks < 5 { 0.0 } else { s };
                *chunks += 1;
                out.push(Hit { at, score: s });
                Ok(())
            })?;
        }
        Ok(())
    }
    fn name(&self) -> String {
        "oww".into()
    }
}

pub struct KwsDet {
    stream: KwsStream,
}

impl KwsDet {
    pub fn new(args: &Args) -> Result<Self> {
        let dir = args.get("model").map(PathBuf::from).unwrap_or(models_dir().join("kws/gigaspeech"));
        let model = KwsModel::load(&dir, !args.flag("fp32"), SessionOpts::default())?;
        let text = std::fs::read_to_string(args.req("keywords")?)?;
        let kws = model.parse_keywords(&text, args.num("boost", 1.0), args.num("threshold", 0.25))?;
        let mut stream = KwsStream::new(model, &kws)?;
        stream.num_trailing_blanks = args.num("trailing-blanks", 1);
        stream.beam = args.num("beam", 4);
        Ok(Self { stream })
    }
}

impl Detector for KwsDet {
    fn push(&mut self, samples: &[f32], pos: usize, out: &mut Vec<Hit>) -> Result<()> {
        // 10 ms steps: a detection is stamped with the audio position at
        // which it was available, which is what a live listener would see.
        let mut fed = 0;
        for piece in samples.chunks(160) {
            fed += piece.len();
            for _ in self.stream.accept(piece)? {
                out.push(Hit { at: pos + fed, score: 1.0 });
            }
        }
        Ok(())
    }
    fn name(&self) -> String {
        "kws".into()
    }
}

/// Runs only the VAD; used to measure its share of the cost.
pub struct NoDet;
impl Detector for NoDet {
    fn push(&mut self, _: &[f32], _: usize, _: &mut Vec<Hit>) -> Result<()> {
        Ok(())
    }
    fn name(&self) -> String {
        "none".into()
    }
}

/// Silero VAD in front of a detector: the detector only runs while speech is
/// present, plus a pre-roll so the start of the wake word and the detector's
/// context window are not lost.
pub struct Gated<D: Detector> {
    vad: SileroVad,
    pub inner: D,
    preroll: VecDeque<f32>,
    preroll_len: usize,
    open: bool,
    silence: usize,
    hangover: usize,
    pending: Vec<f32>,
    pending_pos: usize,
    probs: Vec<f32>,
    pub open_samples: usize,
    pub openings: usize,
}

impl<D: Detector> Gated<D> {
    pub fn new(inner: D, args: &Args) -> Result<Self> {
        let preroll_len = (args.num("preroll", 1.5f32) * 16_000.0) as usize;
        Ok(Self {
            vad: SileroVad::new(&vad_model())?,
            inner,
            preroll: VecDeque::with_capacity(preroll_len + FRAME),
            preroll_len,
            open: false,
            silence: 0,
            hangover: (args.num("hangover", 1.0f32) * 16_000.0) as usize,
            pending: Vec::new(),
            pending_pos: 0,
            probs: Vec::new(),
            open_samples: 0,
            openings: 0,
        })
    }
}

impl<D: Detector> Detector for Gated<D> {
    fn push(&mut self, samples: &[f32], pos: usize, out: &mut Vec<Hit>) -> Result<()> {
        if self.pending.is_empty() {
            self.pending_pos = pos;
        }
        self.pending.extend_from_slice(samples);
        let mut off = 0;
        while self.pending.len() - off >= FRAME {
            let frame_pos = self.pending_pos + off;
            let frame: Vec<f32> = self.pending[off..off + FRAME].to_vec();
            self.probs.clear();
            self.vad.push(&frame, &mut self.probs)?;
            let p = self.probs.first().copied().unwrap_or(0.0);
            if self.open {
                self.inner.push(&frame, frame_pos, out)?;
                self.open_samples += FRAME;
                if p < 0.35 {
                    self.silence += FRAME;
                    if self.silence >= self.hangover {
                        self.open = false;
                    }
                } else {
                    self.silence = 0;
                }
            } else {
                self.preroll.extend(frame.iter().copied());
                while self.preroll.len() > self.preroll_len {
                    self.preroll.pop_front();
                }
                if p >= 0.5 {
                    self.open = true;
                    self.openings += 1;
                    self.silence = 0;
                    let pre: Vec<f32> = self.preroll.drain(..).collect();
                    let start = frame_pos + FRAME - pre.len();
                    self.open_samples += pre.len();
                    self.inner.push(&pre, start, out)?;
                }
            }
            off += FRAME;
        }
        self.pending.drain(..off);
        self.pending_pos += off;
        Ok(())
    }
    fn name(&self) -> String {
        format!("vad+{}", self.inner.name())
    }
    fn gate(&self) -> Option<(usize, usize)> {
        Some((self.open_samples, self.openings))
    }
}

pub fn build(args: &Args) -> Result<Box<dyn Detector>> {
    let engine = args.get("engine").unwrap_or("oww");
    let vad = args.flag("vad");
    Ok(match (engine, vad) {
        ("oww", false) => Box::new(OwwDet::new(args)?),
        ("oww", true) => Box::new(Gated::new(OwwDet::new(args)?, args)?),
        ("kws", false) => Box::new(KwsDet::new(args)?),
        ("kws", true) => Box::new(Gated::new(KwsDet::new(args)?, args)?),
        ("ctc", false) => Box::new(crate::asr::AsrDet::new(args)?),
        ("ctc", true) => Box::new(Gated::new(crate::asr::AsrDet::new(args)?, args)?),
        ("vad", _) => Box::new(Gated::new(NoDet, args)?),
        ("none", _) => Box::new(NoDet),
        (e, _) => anyhow::bail!("unknown engine {e}"),
    })
}
