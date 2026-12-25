//! Recording and testing wake words on the module page Weckwort (`docs/ui-plan.md`,
//! 4.4.3; until phase 3 this lived in the app): a new phrase or one again in three takes,
//! each checked by the runtime without storing anything, then saved; and the live test of
//! a phrase, which shows how much the microphone sounds like it. The runtime asks this
//! window for no consent (it is the user's own window onto the runtime, see
//! `consent::is_manager_app` in the runtime), so neither shows a dialog.
//!
//! The takes come from the microphone of this window; the test listens in the runtime. The
//! demo (`--demo`) takes a synthetic voice and a made-up test instead, so snapshots and
//! tests never open the microphone.

use std::cell::RefCell;
use std::os::windows::io::AsRawHandle;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;

use emberwick_core::privacy;
use emberwick_runtime_client::Client;
use emberwick_runtime_client::protocol::base64;
use emberwick_runtime_client::wakeword::{self as phrase, MicAccess};
use emberwick_speech::capture::{CaptureConfig, CaptureMsg, MicCapture};
use slint::TimerMode;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::IO::CancelSynchronousIo;

use super::*;
use crate::WakeTake;

pub const TAKES: usize = 3;
const RATE: usize = 16_000;
/// A take ends by itself after this long; the phrase takes one or two seconds.
const MAX_TAKE: Duration = Duration::from_secs(4);

// WakeTake.state, as ui/state.slint reads it.
pub const EMPTY: i32 = 0;
pub const RECORDING: i32 = 1;
pub const CHECKING: i32 = 2;
pub const USABLE: i32 = 3;
pub const PROBLEM: i32 = 4;

/// Where takes come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Microphone,
    /// A made-up voice in real time: the demo never opens the microphone.
    Synthetic,
}

/// What a source hands over, on its own thread.
enum Chunk {
    /// 16 kHz mono.
    Audio(Vec<f32>),
    Failed(String),
}

/// A running take. Dropping it stops it and returns once every sample was handed over
/// (`MicCapture` drains the device buffer first).
trait Capture {}

impl Capture for MicCapture {}

/// The demo's voice: quiet room noise with a "phrase" after 0.3 s.
struct Synthetic {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Capture for Synthetic {}

impl Drop for Synthetic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 10 ms of the made-up voice from sample `at` on: a vowel-like tone that comes and goes
/// for 0.9 s, under noise. Deterministic, so tests can count on it.
fn synthetic_chunk(at: usize) -> Vec<f32> {
    (at..at + RATE / 100)
        .map(|n| {
            let t = n as f32 / RATE as f32;
            let noise = ((n as u32).wrapping_mul(2_654_435_761) >> 16) as f32 / 65_536.0 - 0.5;
            let voice = if (0.3..1.2).contains(&t) {
                let syllables = (std::f32::consts::PI * (t - 0.3) / 0.3).sin().abs();
                0.3 * syllables * (2.0 * std::f32::consts::PI * 180.0 * t).sin()
            } else {
                0.0
            };
            voice + 0.004 * noise
        })
        .collect()
}

fn start_source(source: Source, mut sink: impl FnMut(Chunk) + Send + 'static) -> Result<Box<dyn Capture>, String> {
    match source {
        Source::Microphone => MicCapture::start(CaptureConfig::default(), move |msg| match msg {
            CaptureMsg::Audio(a) => sink(Chunk::Audio(a)),
            CaptureMsg::Error(e) => sink(Chunk::Failed(e.to_string())),
            _ => {}
        })
        .map(|c| Box::new(c) as Box<dyn Capture>)
        .map_err(|e| e.to_string()),
        Source::Synthetic => {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let thread = std::thread::Builder::new()
                .name("wakeword-synthetic".into())
                .spawn(move || {
                    let mut at = 0;
                    while !flag.load(Ordering::Acquire) {
                        sink(Chunk::Audio(synthetic_chunk(at)));
                        at += RATE / 100;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(Box::new(Synthetic {
                stop,
                thread: Some(thread),
            }))
        }
    }
}

/// -60 dBFS … 0 dBFS onto 0 … 1, for the level bar.
fn level_of(chunk: &[f32]) -> f32 {
    let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
    ((20.0 * rms.max(1e-6).log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Recording {
    index: usize,
    capture: Box<dyn Capture>,
    pcm: Arc<Mutex<Vec<f32>>>,
    level: Arc<Mutex<f32>>,
    failed: Arc<Mutex<Option<String>>>,
    started: Instant,
}

/// The live test of one phrase: a test subscription on a connection and thread of its
/// own. Dropping it closes the connection, which ends the subscription.
struct Test {
    id: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Test {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            // The thread waits in a blocking read of the pipe; cancel it a few times
            // until it noticed. It is not joined: closing never waits on the runtime.
            for _ in 0..5 {
                if t.is_finished() {
                    break;
                }
                // SAFETY: the handle is valid while the JoinHandle lives.
                let _ = unsafe { CancelSynchronousIo(HANDLE(t.as_raw_handle())) };
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

enum TestMsg {
    Started(f32),
    Score { confidence: f32, level: f32, gate: bool },
    Detected(f32),
    State(String),
    Failed(String),
}

/// What the form records: a new phrase, or one of the user's again.
#[derive(Default)]
struct Form {
    open: bool,
    /// Recording again: the phrase's id and name.
    again: Option<(String, String)>,
    /// The text of a new phrase as typed.
    text: String,
    pcm: [Option<Vec<f32>>; TAKES],
}

impl Form {
    /// The phrase the takes are of.
    fn phrase(&self) -> String {
        match &self.again {
            Some((_, name)) => name.clone(),
            None => self.text.trim().to_string(),
        }
    }

    /// What the text field shows: as typed, so the space between two words survives
    /// until the next one is typed.
    fn shown(&self) -> String {
        match &self.again {
            Some((_, name)) => name.clone(),
            None => self.text.clone(),
        }
    }

    /// Whom `wakeword.add_samples` is for: the phrase recorded again, or a new text.
    fn target(&self) -> Value {
        match &self.again {
            Some((id, _)) => json!({ "id": id }),
            None => json!({ "phrase": self.phrase() }),
        }
    }

    /// Three usable takes of a phrase with a name.
    fn can_save(&self, states: &[i32]) -> bool {
        !self.phrase().is_empty()
            && self.pcm.iter().all(Option::is_some)
            && states.len() == TAKES
            && states.iter().all(|s| *s == USABLE)
    }
}

struct Rec {
    source: Source,
    demo: bool,
    /// The demo's stand-in for this window's microphone switches.
    demo_microphone: Option<MicAccess>,
    form: Form,
    takes: Rc<VecModel<WakeTake>>,
    recording: Option<Recording>,
    ticker: Timer,
    playing: Arc<AtomicBool>,
    test: Option<Test>,
    detected_until: Option<Instant>,
}

thread_local! {
    static REC: RefCell<Option<Rec>> = const { RefCell::new(None) };
}

fn rec<R>(f: impl FnOnce(&mut Rec) -> R) -> Option<R> {
    REC.with(|r| r.borrow_mut().as_mut().map(f))
}

fn empty_take() -> WakeTake {
    WakeTake {
        state: EMPTY,
        text: tr!("Noch nicht aufgenommen", "Not recorded yet").into(),
    }
}

pub fn init(ui: &ManagerWindow, demo: bool, demo_microphone: Option<MicAccess>) {
    let state = ui.global::<WakeWordsState>();
    let takes = Rc::new(VecModel::from(vec![empty_take(); TAKES]));
    state.set_takes(ModelRc::from(takes.clone()));
    REC.with(|r| {
        *r.borrow_mut() = Some(Rec {
            source: if demo { Source::Synthetic } else { Source::Microphone },
            demo,
            demo_microphone,
            form: Form::default(),
            takes,
            recording: None,
            ticker: Timer::default(),
            playing: Arc::new(AtomicBool::new(false)),
            test: None,
            detected_until: None,
        })
    });
    let w = ui.as_weak();
    state.on_start_recording(move |id| {
        if let Some(ui) = w.upgrade() {
            open_form(&ui, &id);
        }
    });
    let w = ui.as_weak();
    state.on_cancel_recording(move || {
        if let Some(ui) = w.upgrade() {
            close_form(&ui);
        }
    });
    let w = ui.as_weak();
    state.on_phrase_edited(move |text| {
        if let Some(ui) = w.upgrade() {
            rec(|r| r.form.text = text.to_string());
            update_form(&ui);
        }
    });
    let w = ui.as_weak();
    state.on_record(move |i| {
        if let Some(ui) = w.upgrade() {
            start_take(&ui, i as usize);
        }
    });
    let w = ui.as_weak();
    state.on_stop_recording(move || {
        if let Some(ui) = w.upgrade() {
            stop_take(&ui);
        }
    });
    let w = ui.as_weak();
    state.on_play(move |i| {
        if let Some(ui) = w.upgrade() {
            play(&ui, i as usize);
        }
    });
    let w = ui.as_weak();
    state.on_save_takes(move || {
        if let Some(ui) = w.upgrade() {
            save_takes(&ui);
        }
    });
    let w = ui.as_weak();
    state.on_test(move |id, on| {
        if let Some(ui) = w.upgrade() {
            if on {
                start_test(&ui, &id);
            } else {
                stop_test(&ui);
            }
        }
    });
}

/// This window's own microphone, which records the takes.
fn own_microphone() -> MicAccess {
    rec(|r| r.demo_microphone.clone())
        .flatten()
        .unwrap_or_else(|| privacy::microphone().into())
}

/// Says in the form whether Windows lets this window record; true if it does.
fn check_microphone(ui: &ManagerWindow) -> bool {
    let state = ui.global::<WakeWordsState>();
    match own_microphone() {
        MicAccess::Blocked(why) => {
            state.set_record_problem(
                tr!(
                    "Windows lässt {runtime} nicht auf das Mikrofon zugreifen: {why}",
                    "Windows doesn't let {runtime} use the microphone: {why}",
                    runtime = app::RUNTIME_DISPLAY_NAME,
                    why = why
                )
                .into(),
            );
            false
        }
        _ => {
            state.set_record_problem(SharedString::new());
            true
        }
    }
}

/// Opens the form: for a new phrase (`id` empty) or for one of the user's again.
pub fn open_form(ui: &ManagerWindow, id: &str) {
    let again = (!id.is_empty())
        .then(|| {
            ui.global::<WakeWordsState>()
                .get_phrases()
                .iter()
                .find(|p| p.id == id)
                .map(|p| (p.id.to_string(), p.name.to_string()))
        })
        .flatten();
    stop_test(ui);
    let changed = rec(|r| {
        let changed = r.form.again != again || !r.form.open;
        if changed {
            let text = std::mem::take(&mut r.form.text);
            r.form = Form {
                open: true,
                // A new phrase keeps what was typed before.
                text: if again.is_none() { text } else { String::new() },
                again,
                ..Form::default()
            };
        }
        changed
    });
    if changed == Some(true) {
        clear_takes(ui);
    }
    check_microphone(ui);
    update_form(ui);
}

/// `--record`: the form for a new phrase, as soon as the page shows.
pub fn open_new(ui: &ManagerWindow) {
    open_form(ui, "");
}

fn close_form(ui: &ManagerWindow) {
    rec(|r| r.form = Form::default());
    clear_takes(ui);
    update_form(ui);
}

/// Leaving the page or closing the window stops recording and testing: neither should
/// go on unseen.
pub fn page_hidden(ui: &ManagerWindow) {
    let had = rec(|r| {
        let had = r.recording.is_some();
        r.recording = None;
        r.ticker.stop();
        had
    });
    stop_test(ui);
    if had == Some(true) {
        ui.global::<WakeWordsState>().set_busy(false);
        for i in 0..TAKES {
            set_take_if(i, RECORDING, empty_take());
        }
    }
}

fn set_take(i: usize, take: WakeTake) {
    rec(|r| r.takes.set_row_data(i, take));
}

fn set_take_if(i: usize, state: i32, take: WakeTake) {
    rec(|r| {
        if r.takes.row_data(i).is_some_and(|t| t.state == state) {
            r.takes.set_row_data(i, take);
        }
    });
}

/// Forgets the takes: they were of another phrase.
fn clear_takes(ui: &ManagerWindow) {
    rec(|r| {
        r.recording = None;
        r.ticker.stop();
        r.form.pcm = Default::default();
        for i in 0..TAKES {
            r.takes.set_row_data(i, empty_take());
        }
    });
    let state = ui.global::<WakeWordsState>();
    state.set_similar(SharedString::new());
    state.set_busy(false);
}

/// What the form shows that follows from its state.
fn update_form(ui: &ManagerWindow) {
    let state = ui.global::<WakeWordsState>();
    let Some((open, again, phrase_text, shown, can_save)) = rec(|r| {
        let states: Vec<i32> = r.takes.iter().map(|t| t.state).collect();
        (
            r.form.open,
            r.form.again.as_ref().map(|(_, n)| n.clone()).unwrap_or_default(),
            r.form.phrase(),
            r.form.shown(),
            r.form.can_save(&states),
        )
    }) else {
        return;
    };
    state.set_recording_open(open);
    state.set_recording_for(again.as_str().into());
    if state.get_phrase().as_str() != shown {
        state.set_phrase(shown.as_str().into());
    }
    let note = (!phrase_text.is_empty())
        .then(|| phrase::length_note(&phrase_text))
        .flatten();
    state.set_phrase_note(note.unwrap_or_default().into());
    state.set_phrase_note_kind(if note.is_some() { 2 } else { 0 });
    state.set_can_save(can_save);
}

fn start_take(ui: &ManagerWindow, index: usize) {
    if rec(|r| r.recording.is_some() || r.test.is_some() || index >= TAKES).unwrap_or(true) {
        return;
    }
    if !check_microphone(ui) {
        return;
    }
    let source = rec(|r| r.source).unwrap_or(Source::Microphone);
    let pcm = Arc::new(Mutex::new(Vec::<f32>::with_capacity(RATE * 5)));
    let level = Arc::new(Mutex::new(0.0f32));
    let failed = Arc::new(Mutex::new(None::<String>));
    let (p2, l2, f2) = (pcm.clone(), level.clone(), failed.clone());
    let capture = start_source(source, move |chunk| match chunk {
        Chunk::Audio(a) => {
            *lock(&l2) = level_of(&a);
            lock(&p2).extend_from_slice(&a);
        }
        Chunk::Failed(e) => *lock(&f2) = Some(e),
    });
    let capture = match capture {
        Ok(c) => c,
        Err(e) => {
            toast(
                ui,
                &tr!(
                    "Das Mikrofon startet nicht: {e}",
                    "The microphone doesn't start: {e}",
                    e = e
                ),
                CRITICAL,
            );
            return;
        }
    };
    info!("Weckwort-Aufnahme {} beginnt", index + 1);
    set_take(
        index,
        WakeTake {
            state: RECORDING,
            text: tr!("Sprich jetzt die Phrase …", "Say the phrase now …").into(),
        },
    );
    rec(|r| {
        r.recording = Some(Recording {
            index,
            capture,
            pcm,
            level,
            failed,
            started: Instant::now(),
        });
        let weak = ui.as_weak();
        r.ticker.start(TimerMode::Repeated, Duration::from_millis(50), move || {
            if let Some(ui) = weak.upgrade() {
                tick(&ui);
            }
        });
    });
    ui.global::<WakeWordsState>().set_busy(true);
    update_form(ui);
}

fn tick(ui: &ManagerWindow) {
    let Some((level, elapsed, failed)) = rec(|r| {
        r.recording
            .as_ref()
            .map(|t| (*lock(&t.level), t.started.elapsed(), lock(&t.failed).take()))
    })
    .flatten() else {
        return;
    };
    ui.global::<WakeWordsState>().set_level(level);
    if let Some(e) = failed {
        toast(
            ui,
            &tr!("Aufnahme fehlgeschlagen: {e}", "Recording failed: {e}", e = e),
            CRITICAL,
        );
        stop_take(ui);
    } else if elapsed >= MAX_TAKE {
        stop_take(ui);
    }
}

fn stop_take(ui: &ManagerWindow) {
    let Some(take) = rec(|r| {
        r.ticker.stop();
        r.recording.take()
    })
    .flatten() else {
        return;
    };
    let index = take.index;
    drop(take.capture);
    let pcm = std::mem::take(&mut *lock(&take.pcm));
    info!(
        "Weckwort-Aufnahme {} beendet: {} ms",
        index + 1,
        pcm.len() * 1000 / RATE
    );
    ui.global::<WakeWordsState>().set_busy(false);
    rec(|r| r.form.pcm[index] = Some(pcm));
    check_takes(ui);
}

fn audio_json(pcm: &[f32]) -> Value {
    let bytes: Vec<u8> = pcm
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes())
        .collect();
    json!({ "pcm16_base64": base64::encode(&bytes), "sample_rate": RATE, "channels": 1 })
}

/// Has the runtime check every recorded take (without storing anything), so each row
/// says whether it is usable, with three whether one sounds different, and whether they
/// sound like another of the user's wake words.
fn check_takes(ui: &ManagerWindow) {
    let Some((mut params, recorded)) = rec(|r| {
        let recorded: Vec<(usize, Value)> = r
            .form
            .pcm
            .iter()
            .enumerate()
            .filter_map(|(i, pcm)| pcm.as_ref().map(|pcm| (i, audio_json(pcm))))
            .collect();
        (r.form.target(), recorded)
    }) else {
        return;
    };
    if recorded.is_empty() {
        return;
    }
    for (i, _) in &recorded {
        set_take(
            *i,
            WakeTake {
                state: CHECKING,
                text: tr!("Wird geprüft …", "Checking …").into(),
            },
        );
    }
    params["samples"] = json!(recorded.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>());
    params["dry_run"] = json!(true);
    let indices: Vec<usize> = recorded.iter().map(|(i, _)| *i).collect();
    ui.global::<WakeWordsState>().set_busy(true);
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::WAKEWORD_ADD_SAMPLES, params);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let state = ui.global::<WakeWordsState>();
                state.set_busy(false);
                match r {
                    Ok(v) => {
                        for (i, take) in take_rows(&indices, &v) {
                            set_take(i, take);
                        }
                        state.set_similar(v["similar_message"].as_str().unwrap_or_default().into());
                    }
                    Err(e) => {
                        for i in &indices {
                            set_take(
                                *i,
                                WakeTake {
                                    state: PROBLEM,
                                    text: problem(&e).into(),
                                },
                            );
                        }
                    }
                }
                update_form(&ui);
            });
        })
    });
}

/// The rows of the takes the runtime reported on, in the order they were sent.
fn take_rows(indices: &[usize], v: &Value) -> Vec<(usize, WakeTake)> {
    let Some(report) = v["takes"].as_array() else {
        return Vec::new();
    };
    indices
        .iter()
        .zip(report)
        .map(|(i, t)| {
            let take = if t["ok"] == true {
                let messages: Vec<&str> = t["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let secs = t["speech_ms"].as_u64().unwrap_or(0) as f64 / 1000.0;
                WakeTake {
                    state: USABLE,
                    // Usable, but worth redoing: still counts for saving.
                    text: if messages.is_empty() {
                        tr!(
                            "Gut ({s} s Sprache)",
                            "Good ({s} s of speech)",
                            s = format!("{secs:.1}")
                        )
                    } else {
                        messages.join(" ")
                    }
                    .into(),
                }
            } else {
                WakeTake {
                    state: PROBLEM,
                    text: t["message"].as_str().unwrap_or_default().into(),
                }
            };
            (*i, take)
        })
        .collect()
}

/// What the page says once a phrase is saved.
fn saved_text(name: &str) -> String {
    tr!(
        "„{phrase}“ gespeichert, nur die Merkmale der Aufnahmen, keine Tonaufnahmen. Programme fragen dich, bevor sie es nutzen; im {assistant} von {app} wählst du es unter „Weckwort“ aus.",
        "\"{phrase}\" saved: only the features of the recordings, no audio. Programs ask you before they use it; in the {assistant} of {app} you choose it under \"Wake word\".",
        phrase = name,
        assistant = app::ASSISTANT.get(),
        app = app::DISPLAY_NAME
    )
}

fn save_takes(ui: &ManagerWindow) {
    let Some((mut params, samples, text)) = rec(|r| {
        let samples: Vec<Value> = r.form.pcm.iter().flatten().map(|pcm| audio_json(pcm)).collect();
        (r.form.target(), samples, r.form.phrase())
    }) else {
        return;
    };
    if text.is_empty() || samples.len() < TAKES {
        return;
    }
    params["samples"] = json!(samples);
    params["replace"] = json!(true);
    ui.global::<WakeWordsState>().set_busy(true);
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::WAKEWORD_ADD_SAMPLES, params);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.global::<WakeWordsState>().set_busy(false);
                match r {
                    Ok(v) => {
                        let name = v["phrase"].as_str().unwrap_or(&text).to_string();
                        info!("Weckwort „{name}“ aufgenommen");
                        toast(&ui, &saved_text(&name), GOOD);
                        close_form(&ui);
                        wake::load_days(&ui);
                        refresh(&ui);
                    }
                    Err(e) => {
                        if let Error::Rpc { data: Some(d), .. } = &e {
                            for (i, take) in take_rows(&[0, 1, 2], d) {
                                set_take(i, take);
                            }
                        }
                        toast(&ui, &problem(&e), CRITICAL);
                        update_form(&ui);
                    }
                }
            });
        })
    });
}

fn play(ui: &ManagerWindow, index: usize) {
    let Some((pcm, playing, demo)) = rec(|r| {
        r.form
            .pcm
            .get(index)
            .cloned()
            .flatten()
            .map(|pcm| (pcm, r.playing.clone(), r.demo))
    })
    .flatten() else {
        return;
    };
    // The demo's voice is a test tone; it stays silent.
    if demo || playing.swap(true, Ordering::AcqRel) {
        return;
    }
    ui.global::<WakeWordsState>().set_playing(true);
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("wakeword-play".into())
        .spawn(move || {
            let mut audio = emberwick_tts::Audio {
                samples: pcm
                    .iter()
                    .map(|s| (s.clamp(-1.0, 1.0) * 32_767.0) as i16)
                    .collect(),
                rate: RATE as u32,
            };
            let mut sink = (emberwick_tts::player::Wasapi::factory())();
            let flow = || emberwick_tts::player::Flow::Play;
            if let Err(e) = sink.play(&mut audio, &mut emberwick_tts::player::complete, &flow, &mut || {}) {
                warn!("Wiedergabe der Aufnahme fehlgeschlagen: {e}");
            }
            sink.close();
            playing.store(false, Ordering::Release);
            let _ = weak.upgrade_in_event_loop(|ui| ui.global::<WakeWordsState>().set_playing(false));
        });
    if let Err(e) = spawned {
        warn!("Wiedergabe startet nicht: {e}");
        rec(|r| r.playing.store(false, Ordering::Release));
        ui.global::<WakeWordsState>().set_playing(false);
    }
}

// --------------------------------------------------------------------------- test

fn stop_test(ui: &ManagerWindow) {
    rec(|r| r.test = None);
    let state = ui.global::<WakeWordsState>();
    state.set_testing(SharedString::new());
    state.set_detected(false);
}

/// A `wakeword.state` notification during the test, for people.
fn state_text(p: &Value) -> String {
    match (
        p["state"].as_str().unwrap_or_default(),
        p["reason"].as_str().unwrap_or_default(),
    ) {
        ("listening", _) => tr!("Hört zu. Sag jetzt die Phrase.", "Listening. Say the phrase now.").into(),
        ("paused", reason) => tr!("Pausiert: {why}", "Paused: {why}", why = pause_reason(reason)),
        ("error", "microphone_denied") => phrase::microphone(p)
            .map(|m| match m {
                MicAccess::Blocked(why) => why,
                _ => String::new(),
            })
            .unwrap_or_default(),
        _ => p["message"]
            .as_str()
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| tr!("Hört gerade nicht zu.", "Not listening right now.").into()),
    }
}

fn start_test(ui: &ManagerWindow, id: &str) {
    if id.is_empty() || rec(|r| r.recording.is_some()).unwrap_or(true) {
        return;
    }
    stop_test(ui);
    let demo = rec(|r| r.demo).unwrap_or(false);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let weak = ui.as_weak();
    let send = move |m: TestMsg| {
        let _ = weak.upgrade_in_event_loop(move |ui| on_test_msg(&ui, m));
    };
    let phrase_id = id.to_string();
    let thread = std::thread::Builder::new()
        .name("wakeword-test".into())
        .spawn(move || {
            if demo {
                demo_test(&flag, &send);
                return;
            }
            let run = || -> Result<(), Error> {
                let mut c = Client::connect()?;
                c.hello(crate::CLIENT_NAME)?;
                // The manager needs no consent: no dialog, also not the first time.
                let r = c.call(method::WAKEWORD_SUBSCRIBE, json!({ "id": phrase_id, "test": true }))?;
                send(TestMsg::Started(r["threshold"].as_f64().unwrap_or(0.5) as f32));
                while !flag.load(Ordering::Acquire) {
                    let n = c.wait_notification()?;
                    let p = &n.params;
                    let f = |k: &str| p[k].as_f64().unwrap_or(0.0) as f32;
                    match n.method.as_str() {
                        method::WAKEWORD_SCORE => send(TestMsg::Score {
                            confidence: f("confidence"),
                            level: f("level"),
                            gate: p["gate"] == true,
                        }),
                        method::WAKEWORD_DETECTED => send(TestMsg::Detected(f("confidence"))),
                        method::WAKEWORD_STATE => send(TestMsg::State(state_text(p))),
                        _ => {}
                    }
                }
                Ok(())
            };
            if let Err(e) = run()
                && !flag.load(Ordering::Acquire)
            {
                send(TestMsg::Failed(problem(&e)));
            }
        });
    match thread {
        Ok(t) => {
            rec(|r| {
                r.detected_until = None;
                r.test = Some(Test {
                    id: id.to_string(),
                    stop,
                    thread: Some(t),
                })
            });
            let state = ui.global::<WakeWordsState>();
            state.set_testing(id.into());
            state.set_score(0.0);
            state.set_test_level(0.0);
            state.set_detected(false);
            state.set_test_text(tr!("Verbinde …", "Connecting …").into());
        }
        Err(e) => warn!("Weckwort-Test startet nicht: {e}"),
    }
}

/// The demo's test: a score that rises with each "phrase" every three seconds.
fn demo_test(stop: &AtomicBool, send: &dyn Fn(TestMsg)) {
    send(TestMsg::Started(0.5));
    let mut n: u32 = 0;
    while !stop.load(Ordering::Acquire) {
        let t = (n % 38) as f32 / 38.0;
        let speaking = (0.2..0.6).contains(&t);
        let confidence = if speaking {
            0.15 + 0.6 * ((t - 0.2) / 0.4 * std::f32::consts::PI).sin()
        } else {
            0.12
        };
        send(TestMsg::Score {
            confidence,
            level: if speaking { 0.62 } else { 0.18 },
            gate: speaking,
        });
        if n % 38 == 15 {
            send(TestMsg::Detected(confidence));
        }
        n += 1;
        std::thread::sleep(Duration::from_millis(80));
    }
}

fn on_test_msg(ui: &ManagerWindow, m: TestMsg) {
    let state = ui.global::<WakeWordsState>();
    if state.get_testing().is_empty() {
        return;
    }
    let showing_hit = rec(|r| r.detected_until)
        .flatten()
        .is_some_and(|t| Instant::now() < t);
    let listening = || tr!("Hört zu. Sag jetzt die Phrase.", "Listening. Say the phrase now.");
    match m {
        TestMsg::Started(threshold) => {
            state.set_threshold(threshold);
            state.set_test_text(listening().into());
        }
        TestMsg::Score {
            confidence,
            level,
            gate,
        } => {
            state.set_score(confidence);
            state.set_test_level(level);
            if !showing_hit {
                state.set_detected(false);
                state.set_test_text(
                    if gate {
                        tr!("Sprache erkannt, vergleiche …", "Speech detected, comparing …")
                    } else {
                        listening()
                    }
                    .into(),
                );
            }
        }
        // It fires as soon as the similarity crosses the mark; the bar keeps showing how
        // it goes on rising until the end of the word.
        TestMsg::Detected(confidence) => {
            rec(|r| r.detected_until = Some(Instant::now() + Duration::from_millis(1500)));
            state.set_detected(true);
            state.set_score(confidence);
            state.set_test_text(
                tr!(
                    "Erkannt. Im Alltag reagieren jetzt die Programme, die auf dieses Weckwort hören.",
                    "Detected. Normally the programs listening for this wake word respond now."
                )
                .into(),
            );
        }
        TestMsg::State(text) => state.set_test_text(text.into()),
        TestMsg::Failed(text) => {
            stop_test(ui);
            toast(ui, &text, CRITICAL);
        }
    }
}

/// A phrase was deleted or the list changed: a test of a phrase that is gone ends.
pub fn phrases_changed(ui: &ManagerWindow) {
    let ids: Vec<String> = ui
        .global::<WakeWordsState>()
        .get_phrases()
        .iter()
        .map(|p| p.id.to_string())
        .collect();
    let gone = rec(|r| r.test.as_ref().is_some_and(|t| !ids.contains(&t.id))).unwrap_or(false);
    if gone {
        stop_test(ui);
    }
    let again_gone = rec(|r| {
        r.form
            .again
            .as_ref()
            .is_some_and(|(id, _)| !ids.contains(id))
    })
    .unwrap_or(false);
    if again_gone {
        close_form(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_takes_go_to_the_phrase_recorded_again_or_to_the_new_text() {
        let mut form = Form {
            open: true,
            text: "  Hallo Rechner ".into(),
            ..Form::default()
        };
        assert_eq!(form.target(), json!({ "phrase": "Hallo Rechner" }));
        assert_eq!(form.phrase(), "Hallo Rechner");
        // While typing, the field keeps what was typed: trimming it would swallow the
        // space before the second word.
        form.text = "Hallo ".into();
        assert_eq!(form.shown(), "Hallo ");
        form.again = Some(("a1".into(), "Hey Pilo".into()));
        assert_eq!(form.target(), json!({ "id": "a1" }));
        assert_eq!(form.phrase(), "Hey Pilo");
        assert_eq!(form.shown(), "Hey Pilo");
    }

    #[test]
    fn saving_needs_a_name_and_three_usable_takes() {
        let mut form = Form {
            open: true,
            text: "Hallo Rechner".into(),
            ..Form::default()
        };
        let usable = [USABLE; TAKES];
        assert!(!form.can_save(&usable), "nothing recorded");
        form.pcm = std::array::from_fn(|_| Some(vec![0.0; 10]));
        assert!(form.can_save(&usable));
        assert!(!form.can_save(&[USABLE, PROBLEM, USABLE]));
        assert!(!form.can_save(&[USABLE, CHECKING, USABLE]));
        form.text = "   ".into();
        assert!(!form.can_save(&usable), "no phrase");
    }

    #[test]
    fn the_runtime_report_becomes_one_row_per_take() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let report = json!({ "takes": [
            { "ok": true, "speech_ms": 820, "messages": [] },
            { "ok": true, "speech_ms": 700, "messages": ["Sehr leise.", "Übersteuert."] },
            { "ok": false, "problem": "too_short", "message": "Zu kurz." },
        ]});
        let rows = take_rows(&[2, 0, 1], &report);
        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].0, rows[0].1.state), (2, USABLE));
        assert_eq!(rows[0].1.text, "Gut (0.8 s Sprache)");
        assert_eq!((rows[1].0, rows[1].1.text.as_str()), (0, "Sehr leise. Übersteuert."));
        assert_eq!((rows[2].1.state, rows[2].1.text.as_str()), (PROBLEM, "Zu kurz."));
        assert!(take_rows(&[0], &json!({})).is_empty());
    }

    #[test]
    fn the_synthetic_voice_speaks_after_a_moment_and_never_clips() {
        let quiet = level_of(&synthetic_chunk(0));
        let loud = level_of(&synthetic_chunk(RATE / 2));
        assert!(quiet < 0.3 && loud > 0.6, "{quiet} {loud}");
        let chunk = synthetic_chunk(RATE / 2);
        assert_eq!(chunk.len(), RATE / 100);
        assert!(chunk.iter().all(|s| s.abs() < 0.5));
        // 16-bit PCM as the runtime takes it: two bytes per sample.
        let audio = audio_json(&chunk);
        assert_eq!(audio["sample_rate"], 16_000);
        assert_eq!(
            base64::decode(audio["pcm16_base64"].as_str().unwrap()).unwrap().len(),
            chunk.len() * 2
        );
    }

    /// The demo's source runs on a thread of its own and hands over audio until it is
    /// finished; no microphone is involved.
    #[test]
    fn the_demo_records_without_a_microphone() {
        let got = Arc::new(Mutex::new(Vec::<f32>::new()));
        let g = got.clone();
        let capture = start_source(Source::Synthetic, move |c| {
            if let Chunk::Audio(a) = c {
                lock(&g).extend(a);
            }
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(120));
        drop(capture);
        let n = lock(&got).len();
        assert!(n >= RATE / 100 && n.is_multiple_of(RATE / 100), "{n}");
    }

    #[test]
    fn states_during_the_test_read_for_people() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(state_text(&json!({ "state": "listening" })), "Hört zu. Sag jetzt die Phrase.");
        assert_eq!(
            state_text(&json!({ "state": "paused", "reason": "locked" })),
            "Pausiert: Bildschirm gesperrt"
        );
        let denied = state_text(&json!({ "state": "error", "reason": "microphone_denied", "blocker": "device" }));
        assert_eq!(denied, privacy::Blocker::Device.message());
        assert_eq!(state_text(&json!({ "state": "stopped" })), "Hört gerade nicht zu.");
    }

    #[test]
    fn every_saved_text_names_the_phrase_in_both_languages() {
        for lang in emberwick_core::i18n::Lang::ALL {
            let _l = emberwick_core::i18n::scoped(lang);
            let text = saved_text("Hey Pilo");
            assert!(text.contains("Hey Pilo") && text.contains(app::DISPLAY_NAME), "{text}");
        }
    }
}
