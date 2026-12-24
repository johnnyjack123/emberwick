//! Weckwort page: the phrase, three recordings of it (checked by the runtime, which
//! stores only their features), sensitivity, mains power only, a live test and the
//! trigger statistics. Listening itself happens in the runtime on behalf of the
//! background process; this page only records, configures and tests.

use std::cell::RefCell;
use std::os::windows::io::AsRawHandle;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emberwick_core::config::{Config, WakeSensitivity};
use emberwick_core::ipc::{self, Command};
use emberwick_core::{info, tr, warn};
use emberwick_runtime_client::protocol::{base64, code, method};
use emberwick_runtime_client::{Client, Error as RtError, wakeword as phrase};
use emberwick_speech::capture::{CaptureConfig, CaptureMsg, MicCapture};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::IO::CancelSynchronousIo;

use crate::ui::{self, Severity};
use crate::{AppWindow, WakeDay, WakeState, WakeTake};

const TAKES: usize = 3;
const RATE: usize = 16_000;
/// A take ends by itself after this long; the phrase takes one or two seconds.
const MAX_TAKE: Duration = Duration::from_secs(4);
const STATS_DAYS: u32 = 7;

// WakeTake.state
const EMPTY: i32 = 0;
const RECORDING: i32 = 1;
const CHECKING: i32 = 2;
const GOOD: i32 = 3;
const PROBLEM: i32 = 4;

struct Recording {
    index: usize,
    capture: MicCapture,
    pcm: Arc<Mutex<Vec<f32>>>,
    level: Arc<Mutex<f32>>,
    started: Instant,
}

/// The live test: a test subscription on a thread of its own. Dropping it closes
/// the connection, which ends the subscription and lets the runtime stop listening.
struct Test {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Test {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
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

struct Page {
    phrase: String,
    pcm: [Option<Vec<f32>>; TAKES],
    takes: Rc<VecModel<WakeTake>>,
    recording: Option<Recording>,
    test: Option<Test>,
    /// Normalized phrases the runtime has recordings of, with display text and count.
    stored: Vec<(String, String, usize)>,
    ticker: Timer,
    playing: Arc<AtomicBool>,
    detected_until: Option<Instant>,
}

/// Page index in `ui/app.slint`.
pub const PAGE: i32 = 5;

thread_local! {
    static STATE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    STATE.with(|p| p.borrow_mut().as_mut().map(f))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn sensitivity_names() -> Vec<SharedString> {
    vec![
        tr!("Empfindlich", "Sensitive").into(),
        tr!("Normal", "Normal").into(),
        tr!("Streng", "Strict").into(),
    ]
}

fn sensitivity_index(s: WakeSensitivity) -> i32 {
    match s {
        WakeSensitivity::Sensitive => 0,
        WakeSensitivity::Normal => 1,
        WakeSensitivity::Strict => 2,
    }
}

fn sensitivity_of(i: i32) -> WakeSensitivity {
    match i {
        0 => WakeSensitivity::Sensitive,
        2 => WakeSensitivity::Strict,
        _ => WakeSensitivity::Normal,
    }
}

pub fn init(ui: &AppWindow, config: &Config) {
    let state = ui.global::<WakeState>();
    let takes = Rc::new(VecModel::from(vec![empty_take(); TAKES]));
    state.set_takes(ModelRc::from(takes.clone()));
    state.set_sensitivities(ModelRc::new(VecModel::from(sensitivity_names())));
    apply_config(ui, config);
    STATE.with(|p| {
        *p.borrow_mut() = Some(Page {
            phrase: config.wakeword.phrase.clone(),
            pcm: Default::default(),
            takes,
            recording: None,
            test: None,
            stored: Vec::new(),
            ticker: Timer::default(),
            playing: Arc::new(AtomicBool::new(false)),
            detected_until: None,
        })
    });
    update_phrase_note(ui);
    update_stored(ui);

    let w = ui.as_weak();
    state.on_toggled(move |on| set_enabled(&w.unwrap(), on));
    let w = ui.as_weak();
    state.on_phrase_edited(move |text| {
        let ui = w.unwrap();
        with(|p| p.phrase = text.trim().to_string());
        update_phrase_note(&ui);
        update_stored(&ui);
    });
    let w = ui.as_weak();
    state.on_record(move |i| start_recording(&w.unwrap(), i as usize));
    let w = ui.as_weak();
    state.on_stop_recording(move || stop_recording(&w.unwrap()));
    let w = ui.as_weak();
    state.on_play(move |i| play(&w.unwrap(), i as usize));
    let w = ui.as_weak();
    state.on_save_takes(move || save_takes(&w.unwrap()));
    let w = ui.as_weak();
    state.on_delete_takes(move || {
        ui::confirm(
            &w.unwrap(),
            tr!("Aufnahmen löschen?", "Delete recordings?"),
            tr!(
                "Die gespeicherten Merkmale deiner Aufnahmen werden gelöscht und das Weckwort ausgeschaltet. Um es wieder zu nutzen, nimmst du die Phrase neu auf.",
                "The stored features of your recordings are deleted and the wake word is switched off. To use it again, record the phrase anew."
            ),
            tr!("Löschen", "Delete"),
            "delete-wakeword",
        )
    });
    let w = ui.as_weak();
    state.on_sensitivity_chosen(move |i| {
        let s = sensitivity_of(i);
        save(&w.unwrap(), move |c| c.wakeword.sensitivity = s);
    });
    let w = ui.as_weak();
    state.on_ac_toggled(move |on| save(&w.unwrap(), move |c| c.wakeword.only_on_ac = on));
    let w = ui.as_weak();
    state.on_test(move |on| set_test(&w.unwrap(), on));
    let w = ui.as_weak();
    state.on_refresh_stats(move || refresh(&w.unwrap()));
    let w = ui.as_weak();
    state.on_dismiss_status(move || status(&w.unwrap(), "", Severity::Info));
}

fn empty_take() -> WakeTake {
    WakeTake {
        state: EMPTY,
        text: tr!("Noch nicht aufgenommen", "Not recorded yet").into(),
    }
}

fn apply_config(ui: &AppWindow, config: &Config) {
    let state = ui.global::<WakeState>();
    state.set_enabled(config.wakeword.enabled);
    state.set_phrase(config.wakeword.phrase.clone().into());
    state.set_sensitivity(sensitivity_index(config.wakeword.sensitivity));
    state.set_only_on_ac(config.wakeword.only_on_ac);
}

fn status(ui: &AppWindow, text: &str, severity: Severity) {
    let state = ui.global::<WakeState>();
    state.set_status(text.into());
    state.set_status_severity(severity as i32);
}

/// When the page is shown: what the runtime has stored, and the statistics.
pub fn page_shown(ui: &AppWindow) {
    refresh(ui);
}

/// Leaving the page stops recording and testing: neither should go on unseen.
pub fn page_hidden(ui: &AppWindow) {
    let had = with(|p| {
        let had = p.recording.is_some() || p.test.is_some();
        p.recording = None;
        p.test = None;
        p.ticker.stop();
        had
    });
    if had == Some(true) {
        let state = ui.global::<WakeState>();
        state.set_testing(false);
        for i in 0..TAKES {
            set_take_if(ui, i, RECORDING, empty_take());
        }
    }
}

fn set_take(i: usize, take: WakeTake) {
    with(|p| p.takes.set_row_data(i, take));
}

fn set_take_if(_ui: &AppWindow, i: usize, state: i32, take: WakeTake) {
    with(|p| {
        if p.takes.row_data(i).is_some_and(|t| t.state == state) {
            p.takes.set_row_data(i, take);
        }
    });
}

fn update_phrase_note(ui: &AppWindow) {
    let text = with(|p| p.phrase.clone()).unwrap_or_default();
    let state = ui.global::<WakeState>();
    let note = if text.is_empty() {
        None
    } else {
        phrase::length_note(&text)
    };
    state.set_phrase_note(note.unwrap_or_default().into());
    state.set_phrase_note_kind(if note.is_some() { 2 } else { 0 });
    update_can_save(ui);
}

fn update_can_save(ui: &AppWindow) {
    let ok = with(|p| {
        !p.phrase.is_empty()
            && p.pcm.iter().all(Option::is_some)
            && (0..TAKES).all(|i| p.takes.row_data(i).is_some_and(|t| t.state == GOOD))
    })
    .unwrap_or(false);
    ui.global::<WakeState>().set_can_save(ok);
}

fn update_stored(ui: &AppWindow) {
    let (text, has) = with(|p| {
        let norm = phrase::normalize(&p.phrase);
        let current = p.stored.iter().find(|(n, _, _)| *n == norm);
        let text = match (current, p.stored.first()) {
            (Some((_, display, n)), _) => tr!(
                "Gespeichert: {n} Aufnahmen von „{phrase}“.",
                "Stored: {n} recordings of \"{phrase}\".",
                n = n,
                phrase = display
            ),
            (None, Some((_, display, _))) => tr!(
                "Gespeichert sind Aufnahmen von „{phrase}“, nicht von der Phrase oben.",
                "Stored are recordings of \"{phrase}\", not of the phrase above.",
                phrase = display
            ),
            (None, None) => tr!(
                "Noch keine Aufnahmen gespeichert.",
                "No recordings stored yet."
            )
            .to_string(),
        };
        (text, current.is_some())
    })
    .unwrap_or_default();
    let state = ui.global::<WakeState>();
    state.set_stored(text.into());
    state.set_has_stored(has || with(|p| !p.stored.is_empty()).unwrap_or(false));
}

// ------------------------------------------------------------------ runtime

/// Runs `f` with a runtime connection on a thread, then `done` on the UI thread.
fn with_runtime<T: Send + 'static>(
    ui: &AppWindow,
    f: impl FnOnce(&mut Client) -> Result<T, RtError> + Send + 'static,
    done: impl FnOnce(&AppWindow, Result<T, RtError>) + Send + 'static,
) {
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("wakeword-page".into())
        .spawn(move || {
            let result = Client::connect().and_then(|mut c| {
                c.hello(emberwick_core::app::RUNTIME_CLIENT_NAME)?;
                f(&mut c)
            });
            let _ = weak.upgrade_in_event_loop(move |ui| done(&ui, result));
        });
    if let Err(e) = spawned {
        warn!("Weckwort-Seite: Thread startet nicht: {e}");
    }
}

fn error_text(e: &RtError) -> String {
    match e {
        RtError::Rpc {
            code: c, message, ..
        } if *c == code::MODEL_MISSING => tr!(
            "{message} Die Modelle lädst du auf der Seite „Modelle“ herunter (Paket „Weckwort“).",
            "{message} Download the models on the \"Models\" page (package \"Wake word\").",
            message = message
        ),
        RtError::Rpc { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

fn refresh(ui: &AppWindow) {
    with_runtime(
        ui,
        |c| {
            let enrollments = c.call(method::WAKEWORD_ENROLLMENTS, json!({}))?;
            let stats = c.call(method::WAKEWORD_STATS, json!({ "days": STATS_DAYS }))?;
            Ok((enrollments, stats))
        },
        |ui, r| match r {
            Ok((enrollments, stats)) => {
                let list = enrollments["enrollments"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|e| {
                                (
                                    e["normalized"].as_str().unwrap_or_default().to_string(),
                                    e["phrase"].as_str().unwrap_or_default().to_string(),
                                    e["takes"].as_u64().unwrap_or(0) as usize,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                with(|p| p.stored = list);
                update_stored(ui);
                show_stats(ui, &stats);
            }
            Err(e) => {
                warn!("Weckwort-Seite: Laufzeit nicht erreichbar: {e}");
                ui.global::<WakeState>()
                    .set_stats_summary(error_text(&e).into());
            }
        },
    );
}

fn show_stats(ui: &AppWindow, stats: &Value) {
    let total = stats["detections"].as_u64().unwrap_or(0);
    let wrong = stats["false_triggers"].as_u64().unwrap_or(0);
    let per_day = wrong as f64 / STATS_DAYS as f64;
    let summary = if total == 0 {
        tr!(
            "In den letzten {days} Tagen hat das Weckwort nicht ausgelöst.",
            "The wake word hasn't triggered in the last {days} days.",
            days = STATS_DAYS
        )
    } else {
        tr!(
            "In den letzten {days} Tagen: {total}× ausgelöst, davon {wrong}× vermutlich versehentlich ({per_day} pro Tag). Als versehentlich zählt, wenn du den Assistenten danach ohne Frage schließt.",
            "In the last {days} days: triggered {total} times, {wrong} of them probably by mistake ({per_day} a day). It counts as a mistake when you close the assistant without asking anything.",
            days = STATS_DAYS,
            total = total,
            wrong = wrong,
            per_day = format!("{per_day:.1}")
        )
    };
    let days: Vec<WakeDay> = stats["days"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| WakeDay {
            date: d["date"].as_str().unwrap_or_default().into(),
            text: tr!(
                "{n}× ausgelöst, davon {f}× versehentlich",
                "triggered {n} times, {f} of them by mistake",
                n = d["detections"],
                f = d["false_triggers"]
            )
            .into(),
        })
        .collect();
    let state = ui.global::<WakeState>();
    state.set_stats_summary(summary.into());
    state.set_days(ModelRc::new(VecModel::from(days)));
}

// ----------------------------------------------------------------- settings

/// Applies `change` to the saved settings and tells the background process.
fn save(ui: &AppWindow, change: impl FnOnce(&mut Config)) {
    // From disk, not from the settings page: its unsaved edits stay its own.
    let mut config = Config::load().config;
    change(&mut config);
    if let Err(e) = config.save_to(&emberwick_core::paths::config_file()) {
        emberwick_core::error!("Weckwort-Einstellungen nicht gespeichert: {e}");
        status(
            ui,
            &tr!("Speichern fehlgeschlagen: {e}", "Couldn't save: {e}", e = e),
            Severity::Error,
        );
        return;
    }
    info!("Weckwort-Einstellungen gespeichert");
    crate::settings::adopt(ui, &config, &["wakeword", "runtime.wakeword"]);
    apply_config(ui, &config);
    std::thread::spawn(|| {
        if let Err(e) = ipc::send_to_daemon(Command::ConfigChanged) {
            info!("ConfigChanged nicht zugestellt: {e}");
        }
    });
}

fn set_enabled(ui: &AppWindow, on: bool) {
    let norm = with(|p| phrase::normalize(&p.phrase)).unwrap_or_default();
    let stored = with(|p| p.stored.iter().any(|(n, _, _)| *n == norm)).unwrap_or(false);
    let shown = ui.global::<WakeState>().get_phrase().to_string();
    save(ui, |c| {
        c.wakeword.enabled = on;
        if on {
            // Switching it on here means the runtime may provide it.
            c.runtime.wakeword.enabled = true;
            if c.wakeword.phrase.trim().is_empty() && stored {
                c.wakeword.phrase = shown;
            }
        }
    });
    if on && !stored {
        status(
            ui,
            tr!(
                "Eingeschaltet. Das Weckwort hört zu, sobald du die Phrase dreimal aufgenommen und übernommen hast.",
                "Switched on. The wake word listens once you've recorded the phrase three times and saved the recordings."
            ),
            Severity::Info,
        );
    }
}

// ---------------------------------------------------------------- recording

fn start_recording(ui: &AppWindow, index: usize) {
    if with(|p| p.recording.is_some() || p.test.is_some()).unwrap_or(true) {
        return;
    }
    let pcm = Arc::new(Mutex::new(Vec::<f32>::with_capacity(RATE * 5)));
    let level = Arc::new(Mutex::new(0.0f32));
    let failed = Arc::new(Mutex::new(None::<String>));
    let (p2, l2, f2) = (pcm.clone(), level.clone(), failed.clone());
    let capture = MicCapture::start(CaptureConfig::default(), move |msg| match msg {
        CaptureMsg::Audio(chunk) => {
            let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
            // -60 dBFS … 0 dBFS onto 0 … 1.
            *lock(&l2) = ((20.0 * rms.max(1e-6).log10() + 60.0) / 60.0).clamp(0.0, 1.0);
            lock(&p2).extend_from_slice(&chunk);
        }
        CaptureMsg::Error(e) => *lock(&f2) = Some(e.to_string()),
        _ => {}
    });
    let capture = match capture {
        Ok(c) => c,
        Err(e) => {
            status(
                ui,
                &tr!(
                    "Das Mikrofon startet nicht: {e}",
                    "The microphone doesn't start: {e}",
                    e = e
                ),
                Severity::Error,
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
    with(|p| {
        p.recording = Some(Recording {
            index,
            capture,
            pcm,
            level,
            started: Instant::now(),
        });
        let weak = ui.as_weak();
        p.ticker
            .start(TimerMode::Repeated, Duration::from_millis(50), move || {
                if let Some(ui) = weak.upgrade() {
                    tick_recording(&ui, &failed);
                }
            });
    });
    ui.global::<WakeState>().set_busy(true);
}

fn tick_recording(ui: &AppWindow, failed: &Mutex<Option<String>>) {
    let Some((level, elapsed)) = with(|p| {
        p.recording
            .as_ref()
            .map(|r| (*lock(&r.level), r.started.elapsed()))
    })
    .flatten() else {
        return;
    };
    ui.global::<WakeState>().set_level(level);
    if let Some(e) = lock(failed).take() {
        status(
            ui,
            &tr!(
                "Aufnahme fehlgeschlagen: {e}",
                "Recording failed: {e}",
                e = e
            ),
            Severity::Error,
        );
        stop_recording(ui);
    } else if elapsed >= MAX_TAKE {
        stop_recording(ui);
    }
}

fn stop_recording(ui: &AppWindow) {
    let Some(rec) = with(|p| {
        p.ticker.stop();
        p.recording.take()
    })
    .flatten() else {
        return;
    };
    rec.capture.stop();
    let index = rec.index;
    // Joins the capture thread, which hands over the rest of the buffer first.
    drop(rec.capture);
    let pcm = std::mem::take(&mut *lock(&rec.pcm));
    info!(
        "Weckwort-Aufnahme {} beendet: {} ms",
        index + 1,
        pcm.len() * 1000 / RATE
    );
    ui.global::<WakeState>().set_busy(false);
    with(|p| p.pcm[index] = Some(pcm));
    check_takes(ui);
}

fn audio_json(pcm: &[f32]) -> Value {
    let bytes: Vec<u8> = pcm
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes())
        .collect();
    json!({ "pcm16_base64": base64::encode(&bytes), "sample_rate": RATE, "channels": 1 })
}

/// Has the runtime check every recorded take (without storing anything), so each
/// row says whether it is usable, and with three whether one sounds different.
fn check_takes(ui: &AppWindow) {
    let Some((phrase_text, recorded)) = with(|p| {
        let recorded: Vec<(usize, Value)> = p
            .pcm
            .iter()
            .enumerate()
            .filter_map(|(i, pcm)| pcm.as_ref().map(|pcm| (i, audio_json(pcm))))
            .collect();
        (p.phrase.clone(), recorded)
    }) else {
        return;
    };
    if recorded.is_empty() {
        return;
    }
    // The check needs some phrase; the stored one is chosen on saving.
    let phrase_text = if phrase_text.is_empty() {
        "?".to_string()
    } else {
        phrase_text
    };
    for (i, _) in &recorded {
        set_take(
            *i,
            WakeTake {
                state: CHECKING,
                text: tr!("Wird geprüft …", "Checking …").into(),
            },
        );
    }
    let samples: Vec<Value> = recorded.iter().map(|(_, v)| v.clone()).collect();
    let indices: Vec<usize> = recorded.iter().map(|(i, _)| *i).collect();
    ui.global::<WakeState>().set_busy(true);
    with_runtime(
        ui,
        move |c| {
            c.call(
                method::WAKEWORD_ADD_SAMPLES,
                json!({ "phrase": phrase_text, "samples": samples, "dry_run": true }),
            )
        },
        move |ui, r| {
            ui.global::<WakeState>().set_busy(false);
            match r {
                Ok(v) => show_take_report(&indices, &v),
                Err(e) => {
                    for i in &indices {
                        set_take(
                            *i,
                            WakeTake {
                                state: PROBLEM,
                                text: error_text(&e).into(),
                            },
                        );
                    }
                }
            }
            update_can_save(ui);
        },
    );
}

fn show_take_report(indices: &[usize], v: &Value) {
    let Some(report) = v["takes"].as_array() else {
        return;
    };
    for (i, t) in indices.iter().zip(report) {
        let take = if t["ok"] == true {
            let messages: Vec<&str> = t["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let secs = t["speech_ms"].as_u64().unwrap_or(0) as f64 / 1000.0;
            if messages.is_empty() {
                WakeTake {
                    state: GOOD,
                    text: tr!(
                        "Gut ({s} s Sprache)",
                        "Good ({s} s of speech)",
                        s = format!("{secs:.1}")
                    )
                    .into(),
                }
            } else {
                // Usable, but worth redoing: still counts as good for saving.
                WakeTake {
                    state: GOOD,
                    text: messages.join(" ").into(),
                }
            }
        } else {
            WakeTake {
                state: PROBLEM,
                text: t["message"].as_str().unwrap_or_default().into(),
            }
        };
        set_take(*i, take);
    }
}

fn save_takes(ui: &AppWindow) {
    let Some((phrase_text, samples)) = with(|p| {
        let samples: Vec<Value> = p.pcm.iter().flatten().map(|pcm| audio_json(pcm)).collect();
        (p.phrase.clone(), samples)
    }) else {
        return;
    };
    if phrase_text.is_empty() || samples.len() < TAKES {
        return;
    }
    ui.global::<WakeState>().set_busy(true);
    let text = phrase_text.clone();
    with_runtime(
        ui,
        move |c| {
            c.call(
                method::WAKEWORD_ADD_SAMPLES,
                json!({ "phrase": text, "samples": samples, "replace": true }),
            )
        },
        move |ui, r| {
            ui.global::<WakeState>().set_busy(false);
            match r {
                Ok(v) => {
                    show_take_report(&[0, 1, 2], &v);
                    save(ui, |c| c.wakeword.phrase = phrase_text.clone());
                    status(
                        ui,
                        &tr!(
                            "Aufnahmen von „{phrase}“ übernommen. Gespeichert sind nur ihre Merkmale, keine Tonaufnahmen.",
                            "Recordings of \"{phrase}\" saved. Only their features are stored, no audio.",
                            phrase = phrase_text
                        ),
                        Severity::Success,
                    );
                    with(|p| p.pcm = Default::default());
                    for i in 0..TAKES {
                        set_take(i, empty_take());
                    }
                    update_can_save(ui);
                    refresh(ui);
                }
                Err(e) => {
                    if let RtError::Rpc { data: Some(d), .. } = &e {
                        show_take_report(&[0, 1, 2], d);
                    }
                    status(ui, &error_text(&e), Severity::Error);
                }
            }
        },
    );
}

/// After the confirmation dialog.
pub fn delete_confirmed(ui: &AppWindow) {
    with(|p| p.test = None);
    ui.global::<WakeState>().set_testing(false);
    with_runtime(
        ui,
        |c| c.call(method::WAKEWORD_DELETE, json!({})),
        |ui, r| match r {
            Ok(_) => {
                save(ui, |c| c.wakeword.enabled = false);
                status(
                    ui,
                    tr!(
                        "Aufnahmen gelöscht, das Weckwort ist aus.",
                        "Recordings deleted; the wake word is off."
                    ),
                    Severity::Success,
                );
                refresh(ui);
            }
            Err(e) => status(ui, &error_text(&e), Severity::Error),
        },
    );
}

fn play(ui: &AppWindow, index: usize) {
    let Some((pcm, playing)) =
        with(|p| p.pcm[index].clone().map(|pcm| (pcm, p.playing.clone()))).flatten()
    else {
        return;
    };
    if playing.swap(true, Ordering::AcqRel) {
        return;
    }
    ui.global::<WakeState>().set_playing(true);
    let weak: Weak<AppWindow> = ui.as_weak();
    std::thread::spawn(move || {
        let audio = emberwick_tts::Audio {
            samples: pcm
                .iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32_767.0) as i16)
                .collect(),
            rate: RATE as u32,
        };
        let mut sink = (emberwick_tts::player::Wasapi::factory())();
        if let Err(e) = sink.play(&audio, &|| emberwick_tts::player::Flow::Play, &mut || {}) {
            warn!("Wiedergabe der Aufnahme fehlgeschlagen: {e}");
        }
        sink.close();
        playing.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(|ui| ui.global::<WakeState>().set_playing(false));
    });
}

// --------------------------------------------------------------------- test

enum TestMsg {
    Started(f32),
    Score {
        confidence: f32,
        level: f32,
        gate: bool,
    },
    Detected(f32),
    State(String),
    Failed(String),
}

fn set_test(ui: &AppWindow, on: bool) {
    let state = ui.global::<WakeState>();
    if !on {
        with(|p| p.test = None);
        state.set_testing(false);
        return;
    }
    let Some(text) = with(|p| p.phrase.clone()) else {
        return;
    };
    let norm = phrase::normalize(&text);
    let stored = with(|p| {
        p.stored
            .iter()
            .find(|(n, _, _)| *n == norm)
            .or(p.stored.first())
            .map(|s| s.1.clone())
    })
    .flatten();
    let Some(test_phrase) = stored else {
        return;
    };
    let sensitivity = sensitivity_of(state.get_sensitivity()).as_str();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let weak = ui.as_weak();
    let send = move |m: TestMsg| {
        let _ = weak.upgrade_in_event_loop(move |ui| on_test_msg(&ui, m));
    };
    let thread = std::thread::Builder::new()
        .name("wakeword-test".into())
        .spawn(move || {
            let run = || -> Result<(), RtError> {
                let mut c = Client::connect()?;
                c.hello(emberwick_core::app::RUNTIME_CLIENT_NAME)?;
                let r = c.call(
                    method::WAKEWORD_SUBSCRIBE,
                    json!({ "phrase": test_phrase, "sensitivity": sensitivity, "test": true }),
                )?;
                send(TestMsg::Started(
                    r["threshold"].as_f64().unwrap_or(0.5) as f32
                ));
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
                send(TestMsg::Failed(error_text(&e)));
            }
        });
    match thread {
        Ok(t) => {
            with(|p| {
                p.test = Some(Test {
                    stop,
                    thread: Some(t),
                })
            });
            state.set_testing(true);
            state.set_score(0.0);
            state.set_test_level(0.0);
            state.set_detected(false);
            state.set_test_text(tr!("Verbinde …", "Connecting …").into());
        }
        Err(e) => warn!("Weckwort-Test startet nicht: {e}"),
    }
}

/// A `wakeword.state` notification for people.
fn state_text(p: &Value) -> String {
    let reason = p["reason"].as_str().unwrap_or_default();
    match (p["state"].as_str().unwrap_or_default(), reason) {
        ("listening", _) => tr!(
            "Hört zu. Sag jetzt die Phrase.",
            "Listening. Say the phrase now."
        )
        .into(),
        ("paused", "locked") => tr!(
            "Pausiert: Der Bildschirm ist gesperrt.",
            "Paused: the screen is locked."
        )
        .into(),
        ("paused", "screen_off") => tr!(
            "Pausiert: Der Bildschirm ist aus.",
            "Paused: the screen is off."
        )
        .into(),
        ("paused", "microphone_busy") => tr!(
            "Pausiert: Ein anderes Programm nutzt gerade das Mikrofon.",
            "Paused: another program is using the microphone."
        )
        .into(),
        ("paused", "battery") => {
            tr!("Pausiert: Akkubetrieb.", "Paused: running on battery.").into()
        }
        ("paused", _) => tr!(
            "Pausiert, solange der Assistent offen ist.",
            "Paused while the assistant is open."
        )
        .into(),
        _ => p["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| tr!("Hört gerade nicht zu.", "Not listening right now.").into()),
    }
}

fn on_test_msg(ui: &AppWindow, m: TestMsg) {
    let state = ui.global::<WakeState>();
    if !state.get_testing() {
        return;
    }
    let detected_until = with(|p| p.detected_until).flatten();
    let showing_hit = detected_until.is_some_and(|t| Instant::now() < t);
    match m {
        TestMsg::Started(threshold) => {
            state.set_threshold(threshold);
            state.set_test_text(
                tr!(
                    "Hört zu. Sag jetzt die Phrase.",
                    "Listening. Say the phrase now."
                )
                .into(),
            );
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
                        tr!(
                            "Sprache erkannt, vergleiche …",
                            "Speech detected, comparing …"
                        )
                    } else {
                        tr!(
                            "Hört zu. Sag jetzt die Phrase.",
                            "Listening. Say the phrase now."
                        )
                    }
                    .into(),
                );
            }
        }
        // It fires as soon as the similarity crosses the mark; the bar keeps showing
        // how it goes on rising until the end of the word.
        TestMsg::Detected(confidence) => {
            with(|p| p.detected_until = Some(Instant::now() + Duration::from_millis(1500)));
            state.set_detected(true);
            state.set_score(confidence);
            state.set_test_text(
                tr!(
                    "Erkannt. Im Alltag öffnet sich jetzt der Assistent.",
                    "Detected. Normally the assistant opens now."
                )
                .into(),
            );
        }
        TestMsg::State(text) => state.set_test_text(text.into()),
        TestMsg::Failed(text) => {
            with(|p| p.test = None);
            state.set_testing(false);
            status(ui, &text, Severity::Error);
        }
    }
}
