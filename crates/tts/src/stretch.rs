//! Speaking rate for voices that have none (Pocket TTS): WSOLA time stretching, which
//! changes the tempo but not the pitch. It cuts the audio into overlapping 30 ms
//! frames, takes them from the input at `rate` times the output pace, and moves each
//! frame by up to 8 ms to where it continues the previous one best, so the overlap adds
//! up without phase clashes. Works on a stream: blocks in, blocks out.

pub struct Stretch {
    rate: f32,
    /// Output hop; frames are twice as long.
    hop: usize,
    tol: usize,
    window: Vec<f32>,
    /// Input not needed any more is dropped; `base` is the absolute index of `input[0]`.
    input: Vec<f32>,
    base: usize,
    /// Overlap-add buffer of one frame.
    acc: Vec<f32>,
    frame: usize,
    /// Absolute input position of the previous frame.
    prev: usize,
    /// Output samples still to drop (the zeros put in front to start with a full window).
    skip: usize,
}

impl Stretch {
    /// `rate` 1.5 speaks 1.5 times as fast. Rates near 1 pass the audio through.
    pub fn new(sample_rate: u32, rate: f32) -> Self {
        let hop = (sample_rate as usize * 15 / 1000).max(8);
        let tol = sample_rate as usize * 8 / 1000;
        let n = 2 * hop;
        // Periodic Hann: copies a hop apart add up to exactly one.
        let window = (0..n)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos())
            .collect();
        Self {
            rate: rate.clamp(0.5, 2.0),
            hop,
            tol,
            window,
            input: vec![0.0; hop],
            base: 0,
            acc: vec![0.0; n],
            frame: 0,
            prev: 0,
            skip: hop,
        }
    }

    pub fn passes_through(&self) -> bool {
        (self.rate - 1.0).abs() < 0.02
    }

    pub fn push(&mut self, samples: &[i16]) -> Vec<i16> {
        if self.passes_through() {
            return samples.to_vec();
        }
        self.input
            .extend(samples.iter().map(|&s| s as f32 / 32768.0));
        self.run(false)
    }

    /// The rest, once no more input comes.
    pub fn finish(&mut self) -> Vec<i16> {
        if self.passes_through() {
            return Vec::new();
        }
        let n = 2 * self.hop;
        self.input.extend(std::iter::repeat_n(0.0, n + self.tol));
        let mut out = self.run(true);
        let rest: Vec<f32> = self.acc[..self.hop].to_vec();
        self.emit(&rest, &mut out);
        self.acc.iter_mut().for_each(|x| *x = 0.0);
        self.input.clear();
        out
    }

    fn emit(&mut self, samples: &[f32], out: &mut Vec<i16>) {
        let drop = self.skip.min(samples.len());
        self.skip -= drop;
        out.extend(
            samples[drop..]
                .iter()
                .map(|&x| (x * 32768.0).clamp(-32768.0, 32767.0) as i16),
        );
    }

    fn run(&mut self, last: bool) -> Vec<i16> {
        let n = 2 * self.hop;
        let end = self.base + self.input.len();
        let mut out = Vec::new();
        loop {
            let nominal = (self.frame as f64 * self.hop as f64 * self.rate as f64).round() as usize;
            if last && nominal >= end.saturating_sub(n + self.tol) {
                break;
            }
            let natural = self.prev + self.hop;
            if nominal + self.tol + n > end || natural + n > end {
                break;
            }
            let pos = if self.frame == 0 {
                nominal
            } else {
                self.best(nominal, natural)
            };
            let at = pos - self.base;
            for i in 0..n {
                self.acc[i] += self.window[i] * self.input[at + i];
            }
            let done: Vec<f32> = self.acc[..self.hop].to_vec();
            self.emit(&done, &mut out);
            self.acc.copy_within(self.hop.., 0);
            self.acc[self.hop..].iter_mut().for_each(|x| *x = 0.0);
            self.prev = pos;
            self.frame += 1;
            // Keep what the next search and continuation can still reach.
            let next = (self.frame as f64 * self.hop as f64 * self.rate as f64).round() as usize;
            let keep_from = next.saturating_sub(self.tol).min(self.prev + self.hop);
            if keep_from > self.base {
                self.input.drain(..keep_from - self.base);
                self.base = keep_from;
            }
        }
        out
    }

    /// The input position near `nominal` whose first half matches the natural
    /// continuation of the previous frame best (normalised cross-correlation).
    fn best(&self, nominal: usize, natural: usize) -> usize {
        let len = self.hop;
        let target = &self.input[natural - self.base..natural - self.base + len];
        let lo = nominal.saturating_sub(self.tol).max(self.base);
        let hi = nominal + self.tol;
        let mut best = (f32::MIN, nominal.max(lo));
        // Every other offset: half the work, and 1/12 ms apart at 24 kHz is fine enough.
        for pos in (lo..=hi).step_by(2) {
            let cand = &self.input[pos - self.base..pos - self.base + len];
            let (mut dot, mut energy) = (0f32, 1e-9f32);
            for (a, b) in cand.iter().zip(target) {
                dot += a * b;
                energy += a * a;
            }
            let score = dot / energy.sqrt();
            if score > best.0 {
                best = (score, pos);
            }
        }
        best.1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(len: usize) -> Vec<i16> {
        (0..len)
            .map(|i| ((i as f32 * 220.0 * std::f32::consts::TAU / 24_000.0).sin() * 8000.0) as i16)
            .collect()
    }

    fn stretched(rate: f32, input: &[i16], block: usize) -> Vec<i16> {
        let mut s = Stretch::new(24_000, rate);
        let mut out = Vec::new();
        for b in input.chunks(block) {
            out.extend(s.push(b));
        }
        out.extend(s.finish());
        out
    }

    #[test]
    fn normal_rate_passes_through() {
        let t = tone(5000);
        assert_eq!(stretched(1.0, &t, 1920), t);
    }

    #[test]
    fn length_follows_the_rate() {
        let t = tone(48_000);
        for rate in [0.5f32, 0.8, 1.25, 1.5, 2.0] {
            let out = stretched(rate, &t, 1920);
            let want = 48_000.0 / rate;
            let got = out.len() as f32;
            assert!((got - want).abs() < 0.03 * want, "{rate}: {got} vs {want}");
        }
    }

    #[test]
    fn pitch_and_loudness_stay() {
        let t = tone(48_000);
        let out = stretched(1.5, &t, 1000);
        // Zero crossings per second stay those of 220 Hz.
        let mid = &out[2000..out.len() - 2000];
        let crossings = mid.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        let hz = crossings as f32 / 2.0 / (mid.len() as f32 / 24_000.0);
        assert!((hz - 220.0).abs() < 6.0, "{hz} Hz");
        let peak = mid.iter().map(|x| x.unsigned_abs()).max().unwrap();
        assert!((7000..=8400).contains(&peak), "{peak}");
    }

    #[test]
    fn block_size_does_not_matter() {
        let t = tone(30_000);
        assert_eq!(stretched(1.3, &t, 1920), stretched(1.3, &t, 777));
    }
}
