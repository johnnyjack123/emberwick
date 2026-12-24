//! Sound output behind a trait, so tests and measurements play into a null
//! sink and never through the speakers.
//!
//! [`Wasapi`] writes to the default output device in shared mode; Windows
//! converts the voice's format (`AUTOCONVERTPCM`). Only ~80 ms are queued in
//! the device at any time, so stopping is quick, and a stop or pause fades
//! out over 15 ms instead of cutting the waveform (which clicks).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDCLNT_STREAMOPTIONS_NONE, AudioCategory_Speech, AudioClientProperties, IAudioClient,
    IAudioClient2, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM,
    WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::core::{Interface, w};

use crate::com::Apartment;
use crate::engine::{Audio, TtsError};

/// What the player should do; asked every few milliseconds while playing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Play,
    Pause,
    Stop,
}

/// More of a piece that is still being made: asked whenever the player has room.
#[derive(Debug, PartialEq, Eq)]
pub enum More {
    Samples(Vec<i16>),
    /// Nothing new yet; ask again.
    Later,
    /// The piece is complete.
    End,
}

/// For audio that is complete from the start.
pub fn complete() -> More {
    More::End
}

pub trait Sink {
    /// Plays `audio`, extended by what `more` delivers, to its end and returns `true`,
    /// or returns `false` early once `flow` says [`Flow::Stop`]. While `flow` says
    /// [`Flow::Pause`] it holds. `started` is called once the first samples are in the
    /// device.
    fn play(
        &mut self,
        audio: &mut Audio,
        more: &mut dyn FnMut() -> More,
        flow: &dyn Fn() -> Flow,
        started: &mut dyn FnMut(),
    ) -> Result<bool, TtsError>;

    /// Nothing more to play for now: release the device.
    fn close(&mut self) {}
}

/// Builds the sink on the playback thread (COM objects stay on their thread).
pub type SinkFactory = Box<dyn FnOnce() -> Box<dyn Sink> + Send>;

/// Plays into nothing: for tests and measurements. Counts the samples it got.
#[derive(Clone, Default)]
pub struct NullSink {
    /// Take as long as the audio lasts (measurements), or return at once (tests).
    pub realtime: bool,
    pub samples: Arc<AtomicUsize>,
}

impl NullSink {
    pub fn realtime() -> Self {
        Self {
            realtime: true,
            ..Self::default()
        }
    }
}

/// Takes everything `more` has now; `true` once the piece is complete.
fn pull(audio: &mut Audio, more: &mut dyn FnMut() -> More) -> bool {
    loop {
        match more() {
            More::Samples(s) => audio.samples.extend(s),
            More::Later => return false,
            More::End => return true,
        }
    }
}

impl Sink for NullSink {
    fn play(
        &mut self,
        audio: &mut Audio,
        more: &mut dyn FnMut() -> More,
        flow: &dyn Fn() -> Flow,
        started: &mut dyn FnMut(),
    ) -> Result<bool, TtsError> {
        const STEP_MS: u64 = 10;
        started();
        let step = (audio.rate as usize * STEP_MS as usize / 1000).max(1);
        let mut pos = 0;
        let mut ended = false;
        // Paced against a clock: sleeping a fixed step per step would add each
        // sleep's overshoot and stretch the audio.
        let mut t0 = Instant::now();
        loop {
            if !ended {
                ended = pull(audio, more);
            }
            if pos >= audio.samples.len() {
                if ended {
                    break;
                }
                // Waiting for the voice: the clock waits too (a real device would play silence).
                let p = Instant::now();
                std::thread::sleep(Duration::from_millis(2));
                t0 += p.elapsed();
                if flow() == Flow::Stop {
                    return Ok(false);
                }
                continue;
            }
            match flow() {
                Flow::Stop => return Ok(false),
                Flow::Pause => {
                    let p = Instant::now();
                    std::thread::sleep(Duration::from_millis(5));
                    t0 += p.elapsed();
                    continue;
                }
                Flow::Play => {}
            }
            let n = step.min(audio.samples.len() - pos);
            pos += n;
            self.samples.fetch_add(n, Ordering::Relaxed);
            if self.realtime {
                let due =
                    t0 + Duration::from_micros(pos as u64 * 1_000_000 / audio.rate.max(1) as u64);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
        }
        Ok(flow() != Flow::Stop)
    }
}

/// The default output device.
#[derive(Default)]
pub struct Wasapi {
    // The stream's COM objects go before the thread leaves the apartment.
    stream: Option<Stream>,
    com: Option<Apartment>,
}

impl Wasapi {
    pub fn factory() -> SinkFactory {
        Box::new(|| Box::new(Wasapi::default()))
    }
}

const QUEUE_MS: u32 = 80;
const FADE_MS: u32 = 15;

impl Sink for Wasapi {
    fn play(
        &mut self,
        audio: &mut Audio,
        more: &mut dyn FnMut() -> More,
        flow: &dyn Fn() -> Flow,
        started: &mut dyn FnMut(),
    ) -> Result<bool, TtsError> {
        if self.com.is_none() {
            self.com = Some(Apartment::join());
        }
        let mut pos = 0;
        let mut started = Some(started);
        let mut reopened = false;
        loop {
            if self.stream.as_ref().is_none_or(|s| s.rate != audio.rate) {
                self.stream = None;
                self.stream = Some(Stream::open(audio.rate).map_err(out)?);
            }
            let Some(stream) = self.stream.as_mut() else {
                continue;
            };
            match stream.play(audio, more, &mut pos, flow, &mut started) {
                Ok(done) => return Ok(done),
                // Headphones unplugged: continue on the new default device.
                Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED && !reopened => {
                    reopened = true;
                    self.stream = None;
                }
                Err(e) => {
                    self.stream = None;
                    return Err(out(e));
                }
            }
        }
    }

    fn close(&mut self) {
        // The stream's COM objects go before COM is uninitialised.
        self.stream = None;
        self.com = None;
    }
}

impl Drop for Wasapi {
    fn drop(&mut self) {
        self.close();
    }
}

fn out(e: windows::core::Error) -> TtsError {
    TtsError::Output(format!("{:#010x}: {}", e.code().0, e.message().trim()))
}

struct Stream {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    rate: u32,
    buffer: u32,
    running: bool,
    mmcss: Option<HANDLE>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: handles and interfaces owned by this stream, used on this thread.
        unsafe {
            if self.running {
                let _ = self.client.Stop();
            }
            let _ = CloseHandle(self.event);
            if let Some(h) = self.mmcss {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

impl Stream {
    fn open(rate: u32) -> windows::core::Result<Self> {
        // SAFETY: COM is initialised on this thread; every pointer passed below
        // outlives the call that uses it.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            if let Ok(client2) = client.cast::<IAudioClient2>() {
                let props = AudioClientProperties {
                    cbSize: size_of::<AudioClientProperties>() as u32,
                    bIsOffload: false.into(),
                    eCategory: AudioCategory_Speech,
                    Options: AUDCLNT_STREAMOPTIONS_NONE,
                };
                // Best effort: only labels the stream for the system.
                let _ = client2.SetClientProperties(&props);
            }
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // 200 ms of device buffer; how much of it is used is up to `play`.
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                2_000_000,
                0,
                &format,
                None,
            )?;
            let buffer = client.GetBufferSize()?;
            let event = CreateEventW(None, false, false, None)?;
            let rest = (|| {
                client.SetEventHandle(event)?;
                client.GetService::<IAudioRenderClient>()
            })();
            let render = match rest {
                Ok(r) => r,
                Err(e) => {
                    let _ = CloseHandle(event);
                    return Err(e);
                }
            };
            let mut index = 0u32;
            // Failure only means normal priority.
            let mmcss = AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index).ok();
            Ok(Self {
                client,
                render,
                event,
                rate,
                buffer,
                running: false,
                mmcss,
            })
        }
    }

    fn frames(&self, ms: u32) -> u32 {
        (self.rate as u64 * ms as u64 / 1000) as u32
    }

    /// Writes up to `max` frames from `samples` (with `gain` ramping from
    /// `gain.0` to `gain.1` over them); returns how many.
    fn write(
        &self,
        samples: &[i16],
        max: u32,
        gain: Option<(f32, f32)>,
    ) -> windows::core::Result<usize> {
        // SAFETY: running stream on this thread.
        let padding = unsafe { self.client.GetCurrentPadding()? };
        let room = self
            .buffer
            .saturating_sub(padding)
            .min(max.saturating_sub(padding));
        let n = (room as usize).min(samples.len());
        if n == 0 {
            return Ok(0);
        }
        // SAFETY: GetBuffer returns room for `n` 16-bit mono frames, written
        // completely before the matching ReleaseBuffer.
        unsafe {
            let data = self.render.GetBuffer(n as u32)?;
            let dest = std::slice::from_raw_parts_mut(data.cast::<i16>(), n);
            match gain {
                None => dest.copy_from_slice(&samples[..n]),
                Some((from, to)) => {
                    for (k, (d, s)) in dest.iter_mut().zip(samples).enumerate() {
                        let g = from + (to - from) * k as f32 / n as f32;
                        *d = (*s as f32 * g) as i16;
                    }
                }
            }
            self.render.ReleaseBuffer(n as u32, 0)?;
        }
        Ok(n)
    }

    fn start(&mut self) -> windows::core::Result<()> {
        if !self.running {
            // SAFETY: initialised stream on this thread.
            unsafe { self.client.Start()? };
            self.running = true;
        }
        Ok(())
    }

    fn wait(&self, ms: u32) {
        // SAFETY: valid event handle owned by this stream.
        let _ = unsafe { WaitForSingleObject(self.event, ms) };
    }

    /// Lets the queued audio play out (at most `max_ms`).
    fn drain(&self, max_ms: u32) -> windows::core::Result<()> {
        let mut waited = 0;
        // SAFETY: running stream on this thread.
        while unsafe { self.client.GetCurrentPadding()? } > 0 && waited < max_ms {
            self.wait(10);
            waited += 10;
        }
        Ok(())
    }

    /// Fades out over the next samples (consuming them), lets the device play
    /// what it has, and stops it.
    fn fade_and_stop(&mut self, audio: &Audio, pos: &mut usize) -> windows::core::Result<()> {
        let fade = self.frames(FADE_MS) as usize;
        let rest = &audio.samples[(*pos).min(audio.samples.len())..];
        let n = fade.min(rest.len());
        if n > 0 && self.running {
            let mut done = 0;
            while done < n {
                let from = 1.0 - done as f32 / n as f32;
                let w = self.write(&rest[done..n], self.buffer, Some((from, 0.0)))?;
                if w == 0 {
                    self.wait(10);
                }
                done += w;
            }
            *pos += n;
        }
        self.drain(QUEUE_MS + FADE_MS + 100)?;
        if self.running {
            // SAFETY: running stream on this thread.
            unsafe { self.client.Stop()? };
            self.running = false;
        }
        Ok(())
    }

    fn play(
        &mut self,
        audio: &mut Audio,
        more: &mut dyn FnMut() -> More,
        pos: &mut usize,
        flow: &dyn Fn() -> Flow,
        started: &mut Option<&mut dyn FnMut()>,
    ) -> windows::core::Result<bool> {
        let queue = self.frames(QUEUE_MS);
        let mut ended = false;
        loop {
            if !ended {
                ended = pull(audio, more);
            }
            match flow() {
                Flow::Play => {}
                Flow::Pause => {
                    self.fade_and_stop(audio, pos)?;
                    loop {
                        std::thread::sleep(Duration::from_millis(10));
                        match flow() {
                            Flow::Pause => continue,
                            Flow::Play => break,
                            Flow::Stop => {
                                // SAFETY: stopped stream on this thread.
                                unsafe { self.client.Reset()? };
                                return Ok(false);
                            }
                        }
                    }
                }
                Flow::Stop => {
                    self.fade_and_stop(audio, pos)?;
                    // SAFETY: stopped stream on this thread.
                    unsafe { self.client.Reset()? };
                    return Ok(false);
                }
            }
            if *pos >= audio.samples.len() {
                if !ended {
                    // The voice is still making the rest; the device plays what it has.
                    self.wait(5);
                    continue;
                }
                // Everything is queued: wait until it was heard.
                // SAFETY: running stream on this thread.
                if unsafe { self.client.GetCurrentPadding()? } == 0 {
                    return Ok(true);
                }
                self.wait(20);
                continue;
            }
            let n = self.write(&audio.samples[*pos..], queue, None)?;
            *pos += n;
            if n > 0 {
                self.start()?;
                if let Some(f) = started.take() {
                    f();
                }
            }
            self.wait(20);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn audio(ms: u32) -> Audio {
        Audio {
            samples: vec![100; 16 * ms as usize],
            rate: 16_000,
        }
    }

    #[test]
    fn null_sink_plays_everything() {
        let mut sink = NullSink::default();
        let mut started = 0;
        let done = sink
            .play(&mut audio(500), &mut complete, &|| Flow::Play, &mut || started += 1)
            .unwrap();
        assert!(done);
        assert_eq!(started, 1);
        assert_eq!(sink.samples.load(Ordering::Relaxed), 8000);
    }

    #[test]
    fn null_sink_plays_what_arrives_later() {
        let mut sink = NullSink::default();
        let mut blocks = vec![More::End, More::Samples(vec![1; 300]), More::Later, More::Samples(vec![1; 200])];
        let mut more = || blocks.pop().unwrap_or(More::End);
        assert!(sink.play(&mut audio(10), &mut more, &|| Flow::Play, &mut || ()).unwrap());
        assert_eq!(sink.samples.load(Ordering::Relaxed), 160 + 500);
    }

    #[test]
    fn null_sink_stops_when_asked() {
        let mut sink = NullSink::default();
        let calls = Cell::new(0);
        let flow = || {
            calls.set(calls.get() + 1);
            if calls.get() > 3 {
                Flow::Stop
            } else {
                Flow::Play
            }
        };
        assert!(
            !sink
                .play(&mut audio(500), &mut complete, &flow, &mut || ())
                .unwrap()
        );
        assert_eq!(sink.samples.load(Ordering::Relaxed), 3 * 160);
    }

    /// Plays a short tone through the speakers: only by hand
    /// (`cargo test -p emberwick-tts -- --ignored`), never at night.
    #[test]
    #[ignore = "audible"]
    fn wasapi_plays_a_tone() {
        let rate = 22_050;
        let samples = (0..rate / 2)
            .map(|i| {
                ((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 3000.0) as i16
            })
            .collect();
        let mut tone = Audio { samples, rate };
        let mut sink = Wasapi::default();
        assert!(
            sink.play(&mut tone, &mut complete, &|| Flow::Play, &mut || ())
                .unwrap()
        );
        sink.close();
    }
}
