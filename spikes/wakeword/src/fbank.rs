//! Kaldi-compatible log-mel filterbank, matching kaldi-native-fbank as
//! sherpa-onnx configures it (25 ms / 10 ms, povey window, pre-emphasis
//! 0.97, DC removal, 512-point FFT, mel bins 20 Hz … Nyquist − 400 Hz,
//! `snip_edges = false`, no dither). Both the zipformer KWS models and the
//! WeSpeaker / 3D-Speaker embedding models were trained on these features.

use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

const SHIFT: usize = 160;
const LEN: usize = 400;
const PADDED: usize = 512;

pub struct Fbank {
    bins: usize,
    /// Kaldi scales by 32768 unless the model was trained on [-1, 1].
    scale: f32,
    window: Vec<f32>,
    /// Per mel bin: first FFT index and its weights.
    banks: Vec<(usize, Vec<f32>)>,
    fft: Arc<dyn Fft<f32>>,
    buf: Vec<Complex32>,
    scratch: Vec<Complex32>,
    frame: Vec<f32>,
    /// Samples received so far, starting at absolute index `offset`.
    wave: Vec<f32>,
    offset: usize,
    received: usize,
    /// Next frame index to compute.
    next: usize,
}

fn mel_scale(f: f32) -> f32 {
    1127.0 * (1.0 + f / 700.0).ln()
}

impl Fbank {
    pub fn new(bins: usize, normalize_samples: bool) -> Self {
        let a = 2.0 * std::f32::consts::PI / (LEN as f32 - 1.0);
        let window = (0..LEN).map(|i| (0.5 - 0.5 * (a * i as f32).cos()).powf(0.85)).collect();

        let sr = 16_000.0f32;
        let num_fft_bins = PADDED / 2;
        let (low, high) = (20.0f32, sr / 2.0 - 400.0);
        let bin_width = sr / PADDED as f32;
        let (mel_lo, mel_hi) = (mel_scale(low), mel_scale(high));
        let delta = (mel_hi - mel_lo) / (bins as f32 + 1.0);
        let mut banks = Vec::with_capacity(bins);
        for b in 0..bins {
            let left = mel_lo + b as f32 * delta;
            let center = mel_lo + (b as f32 + 1.0) * delta;
            let right = mel_lo + (b as f32 + 2.0) * delta;
            let mut first = None;
            let mut w = Vec::new();
            for i in 0..num_fft_bins {
                let mel = mel_scale(bin_width * i as f32);
                if mel > left && mel < right {
                    let weight = if mel <= center { (mel - left) / (center - left) } else { (right - mel) / (right - center) };
                    if first.is_none() {
                        first = Some(i);
                    }
                    w.push(weight);
                } else if first.is_some() {
                    break;
                }
            }
            banks.push((first.unwrap_or(0), w));
        }

        let fft = FftPlanner::new().plan_fft_forward(PADDED);
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        Self {
            bins,
            scale: if normalize_samples { 1.0 } else { 32768.0 },
            window,
            banks,
            fft,
            buf: vec![Complex32::default(); PADDED],
            scratch,
            frame: vec![0.0; LEN],
            wave: Vec::new(),
            offset: 0,
            received: 0,
            next: 0,
        }
    }

    pub fn dim(&self) -> usize {
        self.bins
    }

    pub fn reset(&mut self) {
        self.wave.clear();
        self.offset = 0;
        self.received = 0;
        self.next = 0;
    }

    /// Frames that are complete without looking past the received samples.
    fn ready(&self, flush: bool) -> usize {
        let n = self.received;
        let mut frames = (n + SHIFT / 2) / SHIFT;
        if flush {
            return frames;
        }
        while frames > 0 && first_sample(frames - 1) + LEN as i64 > n as i64 {
            frames -= 1;
        }
        frames
    }

    /// Appends samples (in [-1, 1]) and writes all newly complete frames to
    /// `out` (row-major, `dim()` values per frame). Returns the frame count.
    pub fn accept(&mut self, samples: &[f32], out: &mut Vec<f32>) -> usize {
        self.wave.extend(samples.iter().map(|s| s * self.scale));
        self.received += samples.len();
        self.compute(false, out)
    }

    /// End of input: computes the last frames with Kaldi's reflection at the end.
    pub fn flush(&mut self, out: &mut Vec<f32>) -> usize {
        self.compute(true, out)
    }

    fn compute(&mut self, flush: bool, out: &mut Vec<f32>) -> usize {
        let ready = self.ready(flush);
        let start = self.next;
        while self.next < ready {
            self.frame_at(self.next, out);
            self.next += 1;
        }
        // Drop samples no later frame needs (keep some for start reflection).
        let keep_from = (first_sample(self.next).max(0) as usize).saturating_sub(LEN);
        if keep_from > self.offset + 4 * LEN {
            let drop = keep_from - self.offset;
            self.wave.drain(..drop);
            self.offset += drop;
        }
        ready - start
    }

    fn frame_at(&mut self, m: usize, out: &mut Vec<f32>) {
        let n = self.received as i64;
        let start = first_sample(m);
        for i in 0..LEN {
            let mut s = start + i as i64;
            // Kaldi mirrors the waveform at both ends when snip_edges = false.
            while s < 0 || s >= n {
                s = if s < 0 { -s - 1 } else { 2 * n - 1 - s };
            }
            self.frame[i] = self.wave[s as usize - self.offset];
        }
        let mean = self.frame.iter().sum::<f32>() / LEN as f32;
        self.frame.iter_mut().for_each(|x| *x -= mean);
        for i in (1..LEN).rev() {
            self.frame[i] -= 0.97 * self.frame[i - 1];
        }
        self.frame[0] -= 0.97 * self.frame[0];
        for i in 0..LEN {
            self.buf[i] = Complex32::new(self.frame[i] * self.window[i], 0.0);
        }
        for c in &mut self.buf[LEN..] {
            *c = Complex32::default();
        }
        self.fft.process_with_scratch(&mut self.buf, &mut self.scratch);
        for (first, w) in &self.banks {
            let mut e = 0.0f32;
            for (k, wk) in w.iter().enumerate() {
                e += wk * self.buf[first + k].norm_sqr();
            }
            out.push(e.max(f32::EPSILON).ln());
        }
    }
}

fn first_sample(m: usize) -> i64 {
    (m * SHIFT + SHIFT / 2) as i64 - (LEN / 2) as i64
}

/// Whole-utterance features (for speaker embeddings).
pub fn compute(samples: &[f32], bins: usize, normalize_samples: bool) -> Vec<f32> {
    let mut fb = Fbank::new(bins, normalize_samples);
    let mut out = Vec::with_capacity(samples.len() / SHIFT * bins + bins);
    fb.accept(samples, &mut out);
    fb.flush(&mut out);
    out
}
