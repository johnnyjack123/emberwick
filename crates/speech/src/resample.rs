//! Sample format conversion, downmix and a polyphase FIR resampler.
//!
//! Shared-mode WASAPI delivers the engine's mix format (usually 48 kHz
//! stereo f32, sometimes 44.1 kHz, int16 or a mono 16 kHz headset). Every
//! engine wants 16 kHz mono f32, so we convert once right after capture.
//!
//! Why not `rubato`: it pulls in an FFT stack for a job that needs one
//! fixed-ratio filter, and its chunked API does not match WASAPI's variable
//! packet sizes. A Kaiser-windowed sinc in polyphase form is ~150 lines,
//! allocation-free in steady state and costs ~4 M multiply-adds per second
//! of 48 kHz input (a few ms of CPU).

use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    U8,
    I16,
    /// Packed 3-byte little-endian samples.
    I24,
    /// Also used for 24 valid bits in a 32-bit container, which WASAPI
    /// left-aligns.
    I32,
    F32,
    F64,
}

impl SampleFormat {
    pub fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn read(self, b: &[u8]) -> f32 {
        match self {
            Self::U8 => (b[0] as f32 - 128.0) / 128.0,
            Self::I16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32_768.0,
            Self::I24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            Self::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            Self::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Self::F64 => f64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8])) as f32,
        }
    }
}

/// Averages all channels of interleaved frames into mono and appends the
/// result to `out`. `block_align` is the byte stride of one frame.
pub fn downmix_to_mono(
    format: SampleFormat,
    channels: usize,
    block_align: usize,
    data: &[u8],
    out: &mut Vec<f32>,
) {
    let width = format.bytes();
    if channels == 0 || block_align < channels * width {
        return;
    }
    let scale = 1.0 / channels as f32;
    out.reserve(data.len() / block_align);
    for frame in data.chunks_exact(block_align) {
        let mut sum = 0.0;
        for ch in 0..channels {
            sum += format.read(&frame[ch * width..]);
        }
        out.push(sum * scale);
    }
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Zeroth-order modified Bessel function of the first kind (Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..64 {
        term *= half / k as f64;
        let t2 = term * term;
        sum += t2;
        if t2 < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// Coefficients beyond this point mean an absurd rate pair (e.g. 44 101 Hz).
const MAX_COEFFS: usize = 2 << 20;

/// Streaming rational resampler (`output / input = up / down`).
pub struct Resampler {
    up: usize,
    down: usize,
    taps: usize,
    /// Phase-major, each phase reversed so the inner loop is a forward dot
    /// product over the history window.
    coeffs: Vec<f32>,
    buf: Vec<f32>,
    /// Index in `buf` of the newest input sample the next output uses.
    idx: usize,
    phase: usize,
    passthrough: bool,
}

impl Resampler {
    /// Passband up to 43.75 % of the lower rate, full attenuation (~80 dB)
    /// at its Nyquist frequency: 7 kHz / 8 kHz for 16 kHz output. Speech
    /// models only look below 8 kHz, so nothing useful is lost and nothing
    /// aliases into the band they see.
    pub fn new(input_rate: u32, output_rate: u32) -> Result<Self, String> {
        if input_rate == 0 || output_rate == 0 {
            return Err(format!("{input_rate} Hz → {output_rate} Hz"));
        }
        let (fin, fout) = (input_rate as usize, output_rate as usize);
        let g = gcd(fin, fout);
        let (up, down) = (fout / g, fin / g);
        if up == down {
            return Ok(Self {
                up: 1,
                down: 1,
                taps: 1,
                coeffs: vec![1.0],
                buf: Vec::new(),
                idx: 0,
                phase: 0,
                passthrough: true,
            });
        }

        let f_lo = fin.min(fout) as f64;
        let (pass, stop) = (0.4375 * f_lo, 0.5 * f_lo);
        let fs_up = (fin * up) as f64;
        let atten = 80.0;
        let beta = 0.1102 * (atten - 8.7);
        // Kaiser's length estimate, at the upsampled rate.
        let n_est = (atten - 7.95) / (2.285 * 2.0 * PI * (stop - pass) / fs_up) + 1.0;
        let taps = (n_est / up as f64).ceil() as usize;
        let n = taps * up;
        if n > MAX_COEFFS {
            return Err(format!("{input_rate} Hz"));
        }

        let cutoff = (pass + stop) / 2.0 / fs_up; // cycles per upsampled sample
        let centre = (n - 1) as f64 / 2.0;
        let i0_beta = bessel_i0(beta);
        let proto: Vec<f64> = (0..n)
            .map(|i| {
                let t = i as f64 - centre;
                let sinc = if t == 0.0 {
                    2.0 * cutoff
                } else {
                    (2.0 * PI * cutoff * t).sin() / (PI * t)
                };
                let r = t / (centre + 0.5);
                let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / i0_beta;
                sinc * window
            })
            .collect();

        let mut coeffs = vec![0f32; n];
        for p in 0..up {
            // Normalising each phase to unity DC gain removes the small
            // per-phase gain ripple a plain `* up` would leave.
            let sum: f64 = (0..taps).map(|k| proto[p + k * up]).sum();
            for k in 0..taps {
                coeffs[p * taps + (taps - 1 - k)] = (proto[p + k * up] / sum) as f32;
            }
        }
        let mut r = Self {
            up,
            down,
            taps,
            coeffs,
            buf: Vec::new(),
            idx: 0,
            phase: 0,
            passthrough: false,
        };
        r.reset();
        Ok(r)
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        if !self.passthrough {
            self.buf.resize(self.taps - 1, 0.0);
            self.idx = self.taps - 1;
        }
        self.phase = 0;
    }

    /// Input samples by which the output lags (group delay).
    pub fn delay_input_samples(&self) -> usize {
        if self.passthrough {
            0
        } else {
            (self.taps * self.up - 1) / (2 * self.up)
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        let taps = self.taps;
        out.reserve(input.len() * self.up / self.down + 1);
        while self.idx < self.buf.len() {
            let window = &self.buf[self.idx + 1 - taps..=self.idx];
            let c = &self.coeffs[self.phase * taps..(self.phase + 1) * taps];
            out.push(dot(window, c));
            self.phase += self.down;
            self.idx += self.phase / self.up;
            self.phase %= self.up;
        }
        let consumed = self.idx + 1 - taps;
        let consumed = consumed.min(self.buf.len());
        self.buf.drain(..consumed);
        self.idx -= consumed;
    }

    /// Pushes the group delay's worth of zeros so the last real input
    /// samples make it to the output.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if self.passthrough {
            return;
        }
        let zeros = vec![0.0; self.delay_input_samples() + 1];
        self.process(&zeros, out);
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Four independent accumulators let LLVM vectorise without fast-math.
    let mut acc = [0f32; 4];
    let (a4, ra) = a.as_chunks::<4>();
    let (b4, rb) = b.as_chunks::<4>();
    for (x, y) in a4.iter().zip(b4) {
        acc[0] += x[0] * y[0];
        acc[1] += x[1] * y[1];
        acc[2] += x[2] * y[2];
        acc[3] += x[3] * y[3];
    }
    let mut sum = (acc[0] + acc[1]) + (acc[2] + acc[3]);
    for (x, y) in ra.iter().zip(rb) {
        sum += x * y;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: u32, secs: f64) -> Vec<f32> {
        let n = (rate as f64 * secs) as usize;
        (0..n)
            .map(|i| (2.0 * PI * freq * i as f64 / rate as f64).sin() as f32 * 0.5)
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt()
    }

    /// Resamples in uneven chunks, like WASAPI packets, and returns the
    /// steady-state part (filter warm-up trimmed).
    fn run(input_rate: u32, x: &[f32]) -> Vec<f32> {
        let mut r = Resampler::new(input_rate, 16_000).unwrap();
        let mut out = Vec::new();
        for chunk in x.chunks(437) {
            r.process(chunk, &mut out);
        }
        r.flush(&mut out);
        let trim = 1600;
        out[trim..out.len() - trim].to_vec()
    }

    #[test]
    fn output_length_matches_ratio() {
        for rate in [8_000u32, 16_000, 22_050, 44_100, 48_000, 96_000] {
            let x = vec![0.1f32; rate as usize * 2];
            let mut r = Resampler::new(rate, 16_000).unwrap();
            let mut out = Vec::new();
            for chunk in x.chunks(480) {
                r.process(chunk, &mut out);
            }
            let expected = 32_000i64;
            assert!(
                (out.len() as i64 - expected).abs() <= 2,
                "{rate}: {}",
                out.len()
            );
        }
    }

    #[test]
    fn passband_is_flat_and_stopband_is_attenuated() {
        for rate in [44_100u32, 48_000] {
            let pass = run(rate, &sine(1_000.0, rate, 1.0));
            let gain = rms(&pass) / (0.5 / 2f64.sqrt());
            assert!((gain - 1.0).abs() < 0.01, "{rate} Hz: 1 kHz gain {gain}");

            let edge = run(rate, &sine(6_500.0, rate, 1.0));
            let gain = rms(&edge) / (0.5 / 2f64.sqrt());
            assert!((gain - 1.0).abs() < 0.02, "{rate} Hz: 6.5 kHz gain {gain}");

            // 12 kHz would alias to 4 kHz, right in the speech band.
            let alias = run(rate, &sine(12_000.0, rate, 1.0));
            let db = 20.0 * (rms(&alias) / (0.5 / 2f64.sqrt())).log10();
            assert!(db < -70.0, "{rate} Hz: 12 kHz leaks at {db:.1} dB");
        }
    }

    #[test]
    fn upsampling_keeps_tone() {
        let y = run(8_000, &sine(1_000.0, 8_000, 1.0));
        let gain = rms(&y) / (0.5 / 2f64.sqrt());
        assert!((gain - 1.0).abs() < 0.01, "gain {gain}");
    }

    #[test]
    fn passthrough_at_16k() {
        let mut r = Resampler::new(16_000, 16_000).unwrap();
        let mut out = Vec::new();
        r.process(&[0.1, 0.2, 0.3], &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3]);
    }

    #[test]
    fn downmix_formats() {
        let mut out = Vec::new();
        // Stereo i16: (16384, -16384) -> 0, (16384, 16384) -> 0.5
        let data: Vec<u8> = [16384i16, -16384, 16384, 16384]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        downmix_to_mono(SampleFormat::I16, 2, 4, &data, &mut out);
        assert_eq!(out, [0.0, 0.5]);

        out.clear();
        let data: Vec<u8> = [0.25f32, 0.75]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        downmix_to_mono(SampleFormat::F32, 2, 8, &data, &mut out);
        assert_eq!(out, [0.5]);

        out.clear();
        // Packed 24-bit: -0.5 = 0xC00000.
        downmix_to_mono(SampleFormat::I24, 1, 3, &[0x00, 0x00, 0xC0], &mut out);
        assert_eq!(out, [-0.5]);

        out.clear();
        // 24 valid bits left-aligned in 32: 0.25 = 0x20000000.
        downmix_to_mono(
            SampleFormat::I32,
            1,
            4,
            &0x2000_0000i32.to_le_bytes(),
            &mut out,
        );
        assert_eq!(out, [0.25]);
    }
}
