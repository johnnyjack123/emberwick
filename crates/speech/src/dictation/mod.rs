//! Live dictation: microphone → VAD → ASR, with live partials, finals and a
//! "ready to send" signal, on background threads.
//!
//! Threads:
//! - capture (WASAPI, MMCSS): resamples to 16 kHz, updates the level meter
//!   and emits [`DictationEvent::Level`], so the ring moves even while the
//!   worker decodes;
//! - loader: loads the engine (Parakeet ~1-1.3 s) while audio is already
//!   being recorded and run through the VAD, so no words are lost;
//! - worker: VAD on every 32 ms frame, partial re-decodes of the open
//!   segment, finals, end of session. Drops the engine when done, so RAM
//!   falls back before the LLM call.
//!
//! ```no_run
//! use emberwick_speech::{Dictation, DictationConfig, DictationEvent, EngineChoice, EngineKind, ModelPaths, OrtRuntime};
//! # fn ui(_: &str) {}
//! let models = ModelPaths::new(r"C:\…\models");
//! let cfg = DictationConfig::new(
//!     EngineChoice::recommended(EngineKind::Parakeet, &models),
//!     models.silero_vad(),
//!     OrtRuntime::Dll(r"C:\…\onnxruntime.dll".into()),
//! );
//! let (dictation, events) = Dictation::start(cfg)?;
//! for ev in events {
//!     match ev {
//!         DictationEvent::Partial { transcript, .. } => ui(&transcript),
//!         DictationEvent::ReadyToSend(text) => ui(&text), // → LLM
//!         DictationEvent::Error(e) => ui(&e.to_string()),
//!         DictationEvent::Ended => break,
//!         _ => {}
//!     }
//! }
//! # Ok::<(), emberwick_speech::SpeechError>(())
//! ```

mod core;
mod recording;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass,
    NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, SetPriorityClass,
};

use self::core::{Core, End, Out};
pub use self::recording::{RecordingTranscript, Segment, transcribe_recording};
use crate::capture::{CaptureConfig, CaptureMsg, MicCapture};
use crate::engine::{EngineChoice, SAMPLE_RATE, SpeechEngine};
use crate::error::{SpeechError, SpeechWarning};
use crate::level::{Level, LevelMeter, LevelTracker};
use crate::ort_env::OrtRuntime;
use crate::vad::{SileroVad, VoiceDetector};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Key press starts; the VAD ends the session after a pause.
    #[default]
    Continuous,
    /// Key down starts, key up ([`Dictation::stop`]) ends; the whole clip is
    /// transcribed then. No silence detection ends anything.
    PushToTalk,
}

/// Timing knobs. Defaults follow the stt-bench spike.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DictationSettings {
    pub mode: Mode,
    /// Silence that closes a segment and triggers its final decode.
    pub segment_silence_ms: u32,
    /// Silence after the last speech until [`DictationEvent::ReadyToSend`].
    /// Longer than `segment_silence_ms`, so a thinking pause does not cut
    /// the request, yet the text is already final when it is sent.
    pub send_silence_ms: u32,
    /// Live preview while speaking.
    pub partials: bool,
    pub partial_interval_ms: u32,
    /// No partial before the segment is this long: shorter audio yields a
    /// garbled word at best, and Whisper tends to loop on it.
    pub first_partial_ms: u32,
    /// Shorter speech is a cough or click and is dropped.
    pub min_speech_ms: u32,
    /// Longer segments are split at a pause (0 = never).
    pub max_segment_ms: u32,
    /// Continuous mode ends with [`DictationEvent::NoSpeech`] after this much
    /// silence without any text (0 = never).
    pub no_speech_timeout_ms: u32,
    pub vad_threshold: f32,
    pub vad_neg_threshold: f32,
    /// Audio kept around detected speech; the VAD fires a little late.
    pub speech_pad_ms: u32,
}

impl Default for DictationSettings {
    fn default() -> Self {
        Self {
            mode: Mode::Continuous,
            segment_silence_ms: 600,
            send_silence_ms: 1200,
            partials: true,
            partial_interval_ms: 500,
            first_partial_ms: 1000,
            min_speech_ms: 250,
            max_segment_ms: 25_000,
            no_speech_timeout_ms: 8_000,
            vad_threshold: 0.5,
            vad_neg_threshold: 0.35,
            speech_pad_ms: 200,
        }
    }
}

pub enum AudioInput {
    Microphone(CaptureConfig),
    /// Pre-recorded 16 kHz mono audio, fed in 10 ms packets. `realtime`
    /// paces it like a microphone; otherwise it is fed as fast as possible
    /// (results are the same, the controller runs on the audio clock).
    /// The end of the samples acts like [`Dictation::stop`].
    Samples {
        pcm: Vec<f32>,
        realtime: bool,
    },
}

pub type VadLoader = Box<dyn FnOnce() -> Result<Box<dyn VoiceDetector>, SpeechError> + Send>;

pub enum VadChoice {
    /// Path to `silero_vad.onnx`.
    Silero(PathBuf),
    Custom(VadLoader),
}

/// Called after every event, e.g. to `PostMessage` the UI thread awake.
pub type Notify = Arc<dyn Fn() + Send + Sync>;
/// Sees every 16 kHz chunk the controller processes, e.g. to save a WAV.
pub type AudioTap = Box<dyn FnMut(&[f32]) + Send>;

pub struct DictationConfig {
    pub engine: EngineChoice,
    pub vad: VadChoice,
    pub ort: OrtRuntime,
    pub input: AudioInput,
    pub settings: DictationSettings,
    /// "Above normal" process priority while dictating: decodes keep their
    /// latency when other programs load the CPU. Restored afterwards.
    pub raise_priority: bool,
    pub notify: Option<Notify>,
    pub audio_tap: Option<AudioTap>,
    /// Audio recorded before the microphone opened (the runtime's wake word buffer
    /// with the start of the sentence). The session holds the microphone's audio
    /// until it arrives (at most [`PREFIX_WAIT`]), decodes it first and drops the
    /// microphone audio it overlaps with.
    pub prefix: Option<PrefixLink>,
}

/// See [`DictationConfig::prefix`].
pub struct PrefixLink {
    /// Told when the microphone's first audio arrives: a prefix taken after that
    /// overlaps it, so no word falls into a gap between the two.
    pub mic_ready: Sender<()>,
    pub prefix: Receiver<Prefix>,
}

/// See [`DictationConfig::prefix`].
pub struct Prefix {
    /// 16 kHz mono.
    pub pcm: Vec<f32>,
    /// When its last sample was captured.
    pub end: SystemTime,
}

/// How long the microphone's audio waits for a [`Prefix`].
pub const PREFIX_WAIT: Duration = Duration::from_secs(3);

impl DictationConfig {
    /// Microphone, continuous mode, default timings.
    pub fn new(engine: EngineChoice, silero_vad: PathBuf, ort: OrtRuntime) -> Self {
        Self {
            engine,
            vad: VadChoice::Silero(silero_vad),
            ort,
            input: AudioInput::Microphone(CaptureConfig::default()),
            settings: DictationSettings::default(),
            raise_priority: true,
            notify: None,
            audio_tap: None,
            prefix: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinalTiming {
    /// Length of the decoded audio.
    pub audio_ms: u32,
    pub decode_ms: u32,
    /// From the end of speech (or the user's stop) until the text was
    /// ready, including the silence wait. `None` for segments split because
    /// they got too long.
    pub latency_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DictationEvent {
    /// Recording runs; audio is buffered from here on.
    Listening {
        device: String,
    },
    /// The engine is loaded; buffered audio is being processed.
    EngineReady {
        engine: String,
        load_ms: u32,
    },
    /// ~30 per second while recording.
    Level(Level),
    SpeechStarted,
    /// Live preview of the open segment. `transcript` = finished segments
    /// plus this preview, ready to display.
    Partial {
        text: String,
        transcript: String,
    },
    /// A segment is final. `transcript` = all final text so far.
    Final {
        text: String,
        transcript: String,
        timing: FinalTiming,
    },
    /// Dictation is complete; this is the text to send.
    ReadyToSend(String),
    /// The session ended without recognised speech.
    NoSpeech,
    Warning(SpeechWarning),
    /// Fatal; [`DictationEvent::Ended`] follows.
    Error(SpeechError),
    /// Microphone closed and engine unloaded. Always the last event. If the
    /// session ended while the engine was still loading (e.g. a very short
    /// push-to-talk), the load finishes in the background and is dropped.
    Ended,
}

#[derive(Clone)]
struct EventTx {
    tx: Sender<DictationEvent>,
    notify: Option<Notify>,
}

impl EventTx {
    fn send(&self, ev: DictationEvent) {
        if self.tx.send(ev).is_ok()
            && let Some(n) = &self.notify
        {
            n();
        }
    }
}

#[derive(Default)]
struct Control {
    /// Shared with the audio source: recording ends the moment the user
    /// stops, even while the worker is still busy with a decode.
    stop: Arc<AtomicBool>,
    cancel: AtomicBool,
    stop_at: Mutex<Option<Instant>>,
    finished: AtomicBool,
    hands_free: AtomicBool,
}

/// A running dictation session. Dropping it cancels the session without
/// waiting; call [`Dictation::wait`] to block until resources are released.
pub struct Dictation {
    control: Arc<Control>,
    level: LevelMeter,
    worker: Option<JoinHandle<()>>,
}

impl Dictation {
    /// Starts recording immediately and loads the engine in parallel.
    /// Fails only on configuration errors (missing model files); device
    /// errors arrive as [`DictationEvent::Error`].
    pub fn start(cfg: DictationConfig) -> Result<(Self, Receiver<DictationEvent>), SpeechError> {
        cfg.engine.check()?;
        if let VadChoice::Silero(path) = &cfg.vad {
            crate::ort_env::check_model(path)?;
        }
        let (tx, rx) = mpsc::channel();
        let events = EventTx {
            tx,
            notify: cfg.notify.clone(),
        };
        let control = Arc::new(Control::default());
        let level = LevelMeter::default();
        let worker = {
            let (control, level) = (control.clone(), level.clone());
            std::thread::Builder::new()
                .name("dictation".into())
                .spawn(move || {
                    run(cfg, &control, level, &events);
                    control.finished.store(true, Ordering::Release);
                    events.send(DictationEvent::Ended);
                })
                .map_err(|e| SpeechError::Engine(e.to_string()))?
        };
        Ok((
            Self {
                control,
                level,
                worker: Some(worker),
            },
            rx,
        ))
    }

    /// Ends recording now (push-to-talk key up, or a second key press in
    /// continuous mode): everything recorded so far is transcribed, then
    /// [`DictationEvent::ReadyToSend`] or [`DictationEvent::NoSpeech`].
    pub fn stop(&self) {
        let mut at = self
            .control
            .stop_at
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        at.get_or_insert_with(Instant::now);
        self.control.stop.store(true, Ordering::Release);
    }

    /// Turns a push-to-talk session into a continuous one: instead of waiting
    /// for [`Dictation::stop`], a pause in speech ends it. For a key that was
    /// let go before anything was said.
    pub fn continue_hands_free(&self) {
        self.control.hands_free.store(true, Ordering::Release);
    }

    /// Discards everything; only [`DictationEvent::Ended`] follows. A decode
    /// in progress finishes first (at most a few hundred ms).
    pub fn cancel(&self) {
        self.control.cancel.store(true, Ordering::Release);
    }

    /// Current input level for the animated ring (lock-free).
    pub fn level(&self) -> Level {
        self.level.get()
    }

    pub fn level_meter(&self) -> LevelMeter {
        self.level.clone()
    }

    /// True once microphone and engine are released.
    pub fn is_finished(&self) -> bool {
        self.control.finished.load(Ordering::Acquire)
    }

    /// Blocks until the session has ended and released everything.
    pub fn wait(mut self) {
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.cancel();
        }
    }
}

/// Raises the process priority class and restores it on drop.
struct PriorityGuard(Option<PROCESS_CREATION_FLAGS>);

impl PriorityGuard {
    fn raise(enabled: bool) -> Self {
        if !enabled {
            return Self(None);
        }
        // SAFETY: pseudo-handle of our own process.
        unsafe {
            let process = GetCurrentProcess();
            let previous = PROCESS_CREATION_FLAGS(GetPriorityClass(process));
            let below_us =
                previous == NORMAL_PRIORITY_CLASS || previous == BELOW_NORMAL_PRIORITY_CLASS;
            if below_us && SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS).is_ok() {
                return Self(Some(previous));
            }
        }
        Self(None)
    }
}

impl Drop for PriorityGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            // SAFETY: pseudo-handle of our own process.
            let _ = unsafe { SetPriorityClass(GetCurrentProcess(), previous) };
        }
    }
}

enum SourceMsg {
    Audio(Vec<f32>, Instant),
    Ended,
    Error(SpeechError),
}

/// Emits a level event at most this often (in samples, ~30 per second).
const LEVEL_EVENT_EVERY: usize = SAMPLE_RATE / 30;

/// Shared by the microphone and the sample feeder: level meter, level
/// events, forwarding to the worker.
struct SourceSink {
    to_worker: Sender<SourceMsg>,
    events: EventTx,
    tracker: LevelTracker,
    since_level: usize,
}

impl SourceSink {
    fn handle(&mut self, msg: CaptureMsg) {
        match msg {
            CaptureMsg::Audio(chunk) => {
                let level = self.tracker.update(&chunk);
                self.since_level += chunk.len();
                if self.since_level >= LEVEL_EVENT_EVERY {
                    self.since_level = 0;
                    self.events.send(DictationEvent::Level(level));
                }
                let _ = self.to_worker.send(SourceMsg::Audio(chunk, Instant::now()));
            }
            CaptureMsg::Opened { device } => self.events.send(DictationEvent::Listening { device }),
            CaptureMsg::Warning(w) => self.events.send(DictationEvent::Warning(w)),
            CaptureMsg::Error(e) => {
                let _ = self.to_worker.send(SourceMsg::Error(e));
            }
            CaptureMsg::Ended => {
                let _ = self.to_worker.send(SourceMsg::Ended);
            }
        }
    }
}

/// Held for its `Drop`: stops and joins the recording thread.
enum Source {
    Mic {
        _capture: MicCapture,
    },
    Feeder {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    },
}

impl Source {
    fn start(
        input: AudioInput,
        stop: Arc<AtomicBool>,
        mut sink: SourceSink,
    ) -> Result<Self, SpeechError> {
        match input {
            AudioInput::Microphone(cfg) => Ok(Self::Mic {
                _capture: MicCapture::start_with_flag(cfg, stop, move |m| sink.handle(m))?,
            }),
            AudioInput::Samples { pcm, realtime } => {
                let flag = stop.clone();
                let thread = std::thread::Builder::new()
                    .name("feeder".into())
                    .spawn(move || feed_samples(&pcm, realtime, &flag, &mut sink))
                    .map_err(|e| SpeechError::Audio(e.to_string()))?;
                Ok(Self::Feeder {
                    stop,
                    thread: Some(thread),
                })
            }
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Self::Feeder { stop, thread } = self {
            stop.store(true, Ordering::Release);
            if let Some(t) = thread.take() {
                let _ = t.join();
            }
        }
    }
}

fn feed_samples(pcm: &[f32], realtime: bool, stop: &AtomicBool, sink: &mut SourceSink) {
    sink.handle(CaptureMsg::Opened {
        device: "Audiodatei".into(),
    });
    let packet = SAMPLE_RATE / 100;
    let start = Instant::now();
    for (i, chunk) in pcm.chunks(packet).enumerate() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        if realtime {
            // Absolute schedule: sleeping per packet would drift.
            let due = start + Duration::from_millis(10 * (i as u64 + 1));
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        sink.handle(CaptureMsg::Audio(chunk.to_vec()));
    }
    sink.handle(CaptureMsg::Ended);
}

/// Maps audio positions to the wall-clock time they were captured, for
/// latency figures.
#[derive(Default)]
struct ArrivalClock(VecDeque<(usize, Instant)>);

impl ArrivalClock {
    fn record(&mut self, end_pos: usize, at: Instant) {
        self.0.push_back((end_pos, at));
        // ~10 s of 10 ms packets is plenty to look back past a silence wait.
        while self.0.len() > 1000 {
            self.0.pop_front();
        }
    }

    fn time_of(&self, pos: usize) -> Option<Instant> {
        let &(end, at) = self.0.iter().find(|(end, _)| *end >= pos)?;
        at.checked_sub(Duration::from_secs_f64(
            (end - pos) as f64 / SAMPLE_RATE as f64,
        ))
    }
}

type Loaded = Result<(Box<dyn SpeechEngine>, u32), SpeechError>;

fn spawn_loader(engine: EngineChoice, ort: OrtRuntime) -> Receiver<Loaded> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("engine-load".into())
        .spawn({
            let tx = tx.clone();
            move || {
                let t = Instant::now();
                let loaded = engine
                    .load(&ort)
                    .map(|e| (e, t.elapsed().as_millis() as u32));
                let _ = tx.send(loaded);
            }
        });
    if let Err(e) = spawned {
        let _ = tx.send(Err(SpeechError::Engine(e.to_string())));
    }
    rx
}

enum Exit {
    Done(End),
    Cancelled,
    Failed(SpeechError),
}

enum PrefixOutcome {
    Go,
    SourceEnded,
    Exit(Exit),
}

/// Samples at the start of a chunk of `len` samples whose last one was captured at
/// `chunk_end` that the prefix ending at `prefix_end` already contains.
fn overlap(len: usize, chunk_end: SystemTime, prefix_end: SystemTime) -> usize {
    let Ok(ahead) = prefix_end.duration_since(chunk_end - Duration::from_secs_f64(len as f64 / SAMPLE_RATE as f64)) else {
        return 0;
    };
    ((ahead.as_secs_f64() * SAMPLE_RATE as f64).round() as usize).min(len)
}

fn run(cfg: DictationConfig, control: &Control, level: LevelMeter, events: &EventTx) {
    let DictationConfig {
        engine,
        vad,
        ort,
        input,
        settings,
        raise_priority,
        notify: _,
        mut audio_tap,
        prefix,
    } = cfg;
    let _priority = PriorityGuard::raise(raise_priority);

    // Microphone first: the user may start talking the moment the key is down.
    let (to_worker, audio_rx) = mpsc::channel();
    let sink = SourceSink {
        to_worker,
        events: events.clone(),
        tracker: LevelTracker::new(level),
        since_level: 0,
    };
    let source = match Source::start(input, control.stop.clone(), sink) {
        Ok(s) => s,
        Err(e) => return events.send(DictationEvent::Error(e)),
    };
    let loader = spawn_loader(engine, ort.clone());

    let exit = (|| {
        let mut vad = match vad {
            VadChoice::Silero(path) => {
                Box::new(SileroVad::load(&ort.environment()?, &path)?) as Box<dyn VoiceDetector>
            }
            VadChoice::Custom(load) => load()?,
        };
        let session = Session {
            core: Core::new(settings, vad.frame_len()),
            engine: None,
            loader,
            clock: ArrivalClock::default(),
            started: Instant::now(),
            outs: Vec::new(),
            events,
        };
        session.run(control, &audio_rx, vad.as_mut(), &mut audio_tap, prefix)
    })();

    // Release the microphone and the models before announcing the result,
    // so the caller's LLM request does not overlap with ~0.8 GB of model.
    drop(source);
    crate::diag::compact_heap();
    match exit {
        Ok(Exit::Done(End::ReadyToSend(text))) => events.send(DictationEvent::ReadyToSend(text)),
        Ok(Exit::Done(End::NoSpeech)) => events.send(DictationEvent::NoSpeech),
        Ok(Exit::Cancelled) => {}
        Ok(Exit::Failed(e)) | Err(e) => events.send(DictationEvent::Error(e)),
    }
}

struct Session<'a> {
    core: Core,
    engine: Option<Box<dyn SpeechEngine>>,
    loader: Receiver<Loaded>,
    clock: ArrivalClock,
    started: Instant,
    outs: Vec<Out>,
    events: &'a EventTx,
}

impl Session<'_> {
    /// The engine is dropped when this returns (it lives in `self`).
    fn run(
        mut self,
        control: &Control,
        audio: &Receiver<SourceMsg>,
        vad: &mut dyn VoiceDetector,
        tap: &mut Option<AudioTap>,
        prefix: Option<PrefixLink>,
    ) -> Result<Exit, SpeechError> {
        let mut ended_early = false;
        if let Some(link) = prefix {
            match self.take_prefix(control, audio, vad, tap, &link)? {
                PrefixOutcome::Go => {}
                PrefixOutcome::SourceEnded => ended_early = true,
                PrefixOutcome::Exit(exit) => return Ok(exit),
            }
        }
        loop {
            if control.cancel.load(Ordering::Acquire) {
                return Ok(Exit::Cancelled);
            }
            if control.hands_free.swap(false, Ordering::AcqRel) {
                self.core.continue_hands_free();
            }

            // Drain everything that arrived, so a slow decode never makes the
            // next partial run on stale audio.
            let mut ended = std::mem::take(&mut ended_early);
            let first = match audio.recv_timeout(Duration::from_millis(20)) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    ended = true;
                    None
                }
            };
            for msg in first.into_iter().chain(audio.try_iter()) {
                match msg {
                    SourceMsg::Audio(chunk, at) => {
                        if let Some(tap) = tap.as_mut() {
                            tap(&chunk);
                        }
                        self.core.push_audio(&chunk, vad, &mut self.outs)?;
                        self.clock.record(self.core.position(), at);
                        // Per chunk, so the end of the session is decided at
                        // the exact audio position even after a long batch.
                        if self.core.has_pending() {
                            self.poll_engine(None)?;
                            self.decode_finals()?;
                        }
                        if let Some(end) = self.core.poll_end() {
                            self.flush_outs(control);
                            return Ok(Exit::Done(end));
                        }
                    }
                    SourceMsg::Ended => ended = true,
                    SourceMsg::Error(e) => return Ok(Exit::Failed(e)),
                }
            }

            self.poll_engine(None)?;
            self.decode_finals()?;
            if let Some(engine) = self.engine.as_mut() {
                self.core.decode_partial(engine.as_mut(), &mut self.outs)?;
            }
            self.flush_outs(control);

            if ended {
                // Source finished (user stop or end of samples): transcribe
                // the rest, waiting for the engine if it is still loading.
                self.core.stop();
                if self.core.has_pending() {
                    self.poll_engine(Some(control))?;
                    self.decode_finals()?;
                    self.flush_outs(control);
                }
                if control.cancel.load(Ordering::Acquire) {
                    return Ok(Exit::Cancelled);
                }
                return Ok(Exit::Done(self.core.finish()));
            }
            if let Some(end) = self.core.poll_end() {
                return Ok(Exit::Done(end));
            }
        }
    }

    /// Waits for the prefix while holding the microphone's audio, then feeds the
    /// prefix and what of the held audio comes after it.
    fn take_prefix(
        &mut self,
        control: &Control,
        audio: &Receiver<SourceMsg>,
        vad: &mut dyn VoiceDetector,
        tap: &mut Option<AudioTap>,
        link: &PrefixLink,
    ) -> Result<PrefixOutcome, SpeechError> {
        let rx = &link.prefix;
        let deadline = Instant::now() + PREFIX_WAIT;
        let mut held: Vec<(Vec<f32>, Instant, SystemTime)> = Vec::new();
        let mut source_ended = false;
        let prefix = loop {
            match rx.try_recv() {
                Ok(p) => break Some(p),
                Err(mpsc::TryRecvError::Disconnected) => break None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if control.cancel.load(Ordering::Acquire) {
                return Ok(PrefixOutcome::Exit(Exit::Cancelled));
            }
            if Instant::now() >= deadline || source_ended {
                break None;
            }
            match audio.recv_timeout(Duration::from_millis(10)) {
                Ok(SourceMsg::Audio(chunk, at)) => {
                    if held.is_empty() {
                        let _ = link.mic_ready.send(());
                    }
                    let wall = SystemTime::now()
                        .checked_sub(at.elapsed())
                        .unwrap_or_else(SystemTime::now);
                    held.push((chunk, at, wall));
                }
                Ok(SourceMsg::Ended) | Err(RecvTimeoutError::Disconnected) => source_ended = true,
                Ok(SourceMsg::Error(e)) => return Ok(PrefixOutcome::Exit(Exit::Failed(e))),
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        let mut feed = |s: &mut Self, chunk: &[f32], at: Instant| -> Result<(), SpeechError> {
            if let Some(tap) = tap.as_mut() {
                tap(chunk);
            }
            s.core.push_audio(chunk, vad, &mut s.outs)?;
            s.clock.record(s.core.position(), at);
            Ok(())
        };
        let cut = match prefix {
            Some(p) => {
                feed(self, &p.pcm, Instant::now())?;
                Some(p.end)
            }
            None => None,
        };
        for (chunk, at, wall) in held {
            let skip = cut.map_or(0, |end| overlap(chunk.len(), wall, end));
            if skip < chunk.len() {
                feed(self, &chunk[skip..], at)?;
            }
        }
        Ok(if source_ended {
            PrefixOutcome::SourceEnded
        } else {
            PrefixOutcome::Go
        })
    }

    fn decode_finals(&mut self) -> Result<(), SpeechError> {
        let started = self.started;
        match self.engine.as_mut() {
            Some(engine) => self.core.decode_finals(
                engine.as_mut(),
                &|| started.elapsed().as_secs_f64() * 1000.0,
                &mut self.outs,
            ),
            None => Ok(()),
        }
    }

    /// Picks up the loaded engine. With `wait_until_cancelled`, blocks until
    /// it is there or the session is cancelled.
    fn poll_engine(&mut self, wait_until_cancelled: Option<&Control>) -> Result<(), SpeechError> {
        if self.engine.is_some() {
            return Ok(());
        }
        let aborted = || SpeechError::Engine("Laden der Spracherkennung abgebrochen".into());
        let loaded = loop {
            match self.loader.recv_timeout(Duration::from_millis(
                if wait_until_cancelled.is_some() {
                    50
                } else {
                    0
                },
            )) {
                Ok(l) => break l,
                Err(RecvTimeoutError::Disconnected) => return Err(aborted()),
                Err(RecvTimeoutError::Timeout) => match wait_until_cancelled {
                    Some(c) if !c.cancel.load(Ordering::Acquire) => continue,
                    _ => return Ok(()),
                },
            }
        };
        let (engine, load_ms) = loaded?;
        self.events.send(DictationEvent::EngineReady {
            engine: engine.name(),
            load_ms,
        });
        self.engine = Some(engine);
        Ok(())
    }

    fn flush_outs(&mut self, control: &Control) {
        let stop_at = *control.stop_at.lock().unwrap_or_else(|p| p.into_inner());
        for out in self.outs.drain(..) {
            let ev = match out {
                Out::SpeechStarted => DictationEvent::SpeechStarted,
                Out::Partial { text, transcript } => DictationEvent::Partial { text, transcript },
                Out::Final {
                    text,
                    transcript,
                    audio_ms,
                    decode_ms,
                    speech_end,
                    ..
                } => {
                    let reference = match speech_end {
                        Some(pos) => self.clock.time_of(pos),
                        None => stop_at,
                    };
                    let latency_ms = reference.map(|t| t.elapsed().as_millis() as u32);
                    DictationEvent::Final {
                        text,
                        transcript,
                        timing: FinalTiming {
                            audio_ms,
                            decode_ms,
                            latency_ms,
                        },
                    }
                }
            };
            self.events.send(ev);
        }
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    #[test]
    fn microphone_audio_the_prefix_already_has_is_dropped() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let ms = |n: u64| Duration::from_millis(n);
        // A 10 ms chunk ending 5 ms before the prefix ends: all of it is old.
        assert_eq!(overlap(160, t - ms(5), t), 160);
        // Ending 5 ms after: the first 5 ms go.
        assert_eq!(overlap(160, t + ms(5), t), 80);
        // Entirely after the prefix: everything stays.
        assert_eq!(overlap(160, t + ms(20), t), 0);
    }
}
