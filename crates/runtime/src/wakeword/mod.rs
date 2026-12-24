//! `wakeword.*`: listening for a phrase the user recorded, for programs that
//! subscribe to it (the assistant's background process, other apps).
//!
//! - **Enrollment**: `wakeword.add_samples` turns 3 recordings into templates
//!   (embeddings of openWakeWord's feature front end, no audio) stored per program
//!   (name and folder) and phrase ([`store`]).
//! - **Listening**: while at least one connection is subscribed, a thread records from
//!   the default microphone (only in the unlocked session with the screen on, while no
//!   other program records, and if asked only on mains power; [`sensors`]). Silero VAD
//!   gates the front end, and subsequence DTW compares it with the templates
//!   ([`detector`], [`matcher`]). A detection goes to the subscriber as
//!   `wakeword.detected`; `wakeword.take_audio` hands out the audio around it once.
//! - Nothing is stored but the templates and a log of detections (time, confidence).
//!   The audio lives in a 14 s ring in memory while listening.
//!
//! Measurements and the choice of the method: `spikes/wakeword/RESULTS.md` and
//! `PLAN.md` (Weckwort).

mod detector;
mod enroll;
#[cfg(test)]
mod eval;
mod features;
mod matcher;
mod mean;
mod sensors;
pub mod source;
mod store;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use emberwick_core::config::{Config, WakeSensitivity};
use emberwick_core::{info, tr, warn};
use emberwick_runtime_client::protocol::{base64, code, method};
use emberwick_runtime_client::wakeword as phrase;

use super::rpc::{self, Params, RpcError};
use super::server::Conn;
use super::service::Service;
use super::{State, modules, power};
use detector::{Detector, Event, Models, RATE, Ring, SubSpec};
use matcher::Template;
use sensors::{Block, Conditions};
use store::{Enrollment, Store, StoredTake};

/// The models' settings key in the [`Service`] (they have no variants).
const KEY: &str = "oww";
/// How long after a detection its audio can be taken.
const TAKE_WINDOW: Duration = Duration::from_secs(10);
const MAX_PRE_MS: u32 = 3_000;
const MAX_TAKE_MS: u32 = 10_000;
/// Detections that can still get feedback (the assistant reports a false trigger
/// when it closes, which can be minutes later).
const RECENT: usize = 50;
/// Conditions that need a system call are looked at this often.
const POLL: Duration = Duration::from_secs(2);
/// Test subscriptions get a score this often while nobody speaks.
const IDLE_SCORE: Duration = Duration::from_millis(400);

pub fn threshold(s: WakeSensitivity) -> f32 {
    // Spike: thresholds at ≤ 0.2 false triggers per hour of speech lay at 0.475–0.525
    // for four phrases.
    match s {
        WakeSensitivity::Sensitive => 0.45,
        WakeSensitivity::Normal => 0.5,
        WakeSensitivity::Strict => 0.55,
    }
}

struct Sub {
    id: u32,
    conn: Arc<Conn>,
    program: String,
    app: String,
    /// Normalized, for matching recordings.
    phrase: String,
    /// As recorded, for notifications.
    display: String,
    templates: Vec<Template>,
    threshold: f32,
    only_on_ac: bool,
    test: bool,
}

struct Pause {
    conn: u32,
    until: Option<Instant>,
}

struct Detection {
    token: String,
    program: String,
    at: Instant,
    word_start: u64,
    word_end: u64,
    taken: bool,
}

struct Recent {
    token: String,
    program: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Listen {
    Stopped,
    Listening,
    Blocked(Block),
    Error,
    Ended,
}

impl Listen {
    fn json(self, message: Option<&str>) -> Value {
        let (state, reason) = match self {
            Listen::Stopped => ("stopped", None),
            Listen::Listening => ("listening", None),
            Listen::Blocked(b) => ("paused", Some(b.id())),
            Listen::Error => ("error", None),
            Listen::Ended => ("stopped", Some("source_ended")),
        };
        let mut v = json!({ "state": state, "reason": reason });
        if let Some(m) = message {
            v["message"] = json!(m);
        }
        v
    }
}

struct Inner {
    subs: Vec<Sub>,
    pauses: Vec<Pause>,
    detections: VecDeque<Detection>,
    recent: VecDeque<Recent>,
    /// The listener thread runs.
    running: bool,
    /// Bumped whenever subscriptions or pauses change.
    generation: u64,
    listen: Listen,
    next_sub: u32,
}

pub struct WakeWord {
    pub service: Service<Models>,
    inner: Mutex<Inner>,
    changed: Condvar,
    ring: Mutex<Ring>,
    store: Store,
    /// Serialises changes to the enrollments file.
    enrollments: Mutex<()>,
    source: source::Factory,
    microphone: bool,
    power: Box<dyn power::Power>,
    tokens: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The program a client is, as for folder approvals: its name from `runtime.hello`
/// plus the folder of its executable, as `name|folder` in lower case (a folder holds
/// no `|`). Enrollments, detections and statistics belong to it, so Emberwick's app and
/// background process share a phrase, and two scripts behind one interpreter do not.
fn program_of(conn: &Conn) -> String {
    let app = conn.app();
    format!("{}|{}", app.name, app.dir()).to_lowercase()
}

impl WakeWord {
    pub fn new(
        service: Service<Models>,
        data_dir: &Path,
        source: source::Factory,
        microphone: bool,
    ) -> Self {
        Self {
            service,
            inner: Mutex::new(Inner {
                subs: Vec::new(),
                pauses: Vec::new(),
                detections: VecDeque::new(),
                recent: VecDeque::new(),
                running: false,
                generation: 0,
                listen: Listen::Stopped,
                next_sub: 1,
            }),
            changed: Condvar::new(),
            ring: Mutex::new(Ring::default()),
            store: Store::new(data_dir.join("wakeword")),
            enrollments: Mutex::new(()),
            source,
            microphone,
            power: power::from_env(),
            tokens: AtomicU64::new(1),
        }
    }

    /// Something keeps the runtime: a subscription listens.
    pub fn listening(&self) -> bool {
        lock(&self.inner).running
    }

    /// For `runtime.status`.
    pub fn status_json(&self) -> Value {
        let inner = lock(&self.inner);
        let mut v = inner.listen.json(None);
        v["subscriptions"] = json!(inner.subs.len());
        v["paused_by"] = json!(inner.pauses.len());
        v
    }

    /// A connection closed: its subscriptions and pauses end.
    pub fn disconnected(&self, conn_id: u32) {
        let mut inner = lock(&self.inner);
        let before = (inner.subs.len(), inner.pauses.len());
        inner.subs.retain(|s| s.conn.id != conn_id);
        inner.pauses.retain(|p| p.conn != conn_id);
        if before != (inner.subs.len(), inner.pauses.len()) {
            inner.generation += 1;
            self.changed.notify_all();
        }
    }

    fn token(&self) -> String {
        let n = self.tokens.fetch_add(1, Ordering::Relaxed);
        let mut h = Sha256::new();
        h.update(n.to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        h.update(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_le_bytes(),
        );
        h.finalize()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

fn load_models(cfg: &Config) -> Result<Models, RpcError> {
    let models = emberwick_core::paths::models_dir();
    let dir = emberwick_models::Package::by_id("wakeword")
        .map(|p| models.join(p.folder.replace('/', "\\")))
        .unwrap_or_default();
    let vad = emberwick_models::Package::by_id("vad")
        .and_then(|p| p.files.first())
        .map(|f| f.path(&models))
        .unwrap_or_default();
    let _ = cfg;
    let env = emberwick_ort::environment(&emberwick_core::paths::ort_dll())
        .map_err(|e| RpcError::unavailable(e.to_string()))?;
    let features = features::Features::load(&env, &dir).map_err(RpcError::unavailable)?;
    let vad = emberwick_speech::vad::SileroVad::load(&env, &vad)
        .map_err(|e| RpcError::unavailable(e.to_string()))?;
    Ok(Models { features, vad })
}

fn sensitivity(p: &Params) -> Result<f32, RpcError> {
    if let Some(t) = p.f32("threshold", 0.2..=0.9)? {
        return Ok(t);
    }
    Ok(match p.str("sensitivity")?.unwrap_or("normal") {
        "sensitive" => threshold(WakeSensitivity::Sensitive),
        "normal" => threshold(WakeSensitivity::Normal),
        "strict" => threshold(WakeSensitivity::Strict),
        other => {
            return Err(RpcError::invalid_params(tr!(
                "Unbekannte Empfindlichkeit „{other}“ (sensitive, normal, strict).",
                "Unknown sensitivity \"{other}\" (sensitive, normal, strict).",
                other = other
            )));
        }
    })
}

fn phrase_param(p: &Params) -> Result<(String, String), RpcError> {
    let text = p.str("phrase")?.unwrap_or("").trim();
    let norm = phrase::normalize(text);
    if norm.is_empty() || norm.chars().count() > 64 {
        return Err(RpcError::invalid_params(tr!(
            "„phrase“ muss 1 bis 64 Zeichen lang sein.",
            "\"phrase\" must be 1 to 64 characters long."
        )));
    }
    Ok((text.split_whitespace().collect::<Vec<_>>().join(" "), norm))
}

fn length_json(text: &str) -> Value {
    let phones = phrase::phones(text);
    let length = match phrase::length(text) {
        phrase::Length::TooShort => "too_short",
        phrase::Length::Short => "short",
        phrase::Length::Good => "good",
    };
    let message = phrase::length_note(text);
    let mut warnings = Vec::new();
    if length != "good" {
        warnings.push(length);
    }
    if text.split_whitespace().count() < 2 {
        warnings.push("single_word");
    }
    json!({ "phones": phones, "length": length, "warnings": warnings, "message": message })
}

/// `wakeword.check {phrase}`: how suitable a phrase is, before recording it.
pub fn check(params: &Map<String, Value>) -> Result<Value, RpcError> {
    let (text, norm) = phrase_param(&Params::new(params))?;
    let mut v = length_json(&text);
    v["phrase"] = json!(text);
    v["normalized"] = json!(norm);
    Ok(v)
}

fn take_problem_text(p: enroll::Problem) -> String {
    match p {
        enroll::Problem::NoSpeech => tr!(
            "Keine Sprache gefunden. Bitte näher am Mikrofon und etwas lauter sprechen.",
            "No speech found. Please speak a little louder and closer to the microphone."
        )
        .into(),
        enroll::Problem::TooShort => tr!(
            "Zu kurz: Bitte die ganze Phrase sprechen.",
            "Too short: please say the whole phrase."
        )
        .into(),
        enroll::Problem::TooLong => tr!(
            "Zu lang: Bitte nur die Phrase sprechen, ohne weitere Wörter.",
            "Too long: please say only the phrase, without other words."
        )
        .into(),
    }
}

fn warning_text(w: enroll::Warning) -> String {
    match w {
        enroll::Warning::Clipped => tr!(
            "Übersteuert: etwas leiser oder weiter weg sprechen.",
            "Distorted: speak a little softer or further away."
        )
        .into(),
        enroll::Warning::Quiet => tr!(
            "Sehr leise: näher ans Mikrofon gehen.",
            "Very quiet: move closer to the microphone."
        )
        .into(),
        enroll::Warning::Different => tr!(
            "Klingt anders als die übrigen Aufnahmen: am besten wiederholen.",
            "Sounds different from the other recordings: best record it again."
        )
        .into(),
    }
}

/// `wakeword.add_samples {phrase, samples: [audio…], replace?, dry_run?}`.
pub fn add_samples(
    conn: &Conn,
    state: &State,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let (text, norm) = phrase_param(&p)?;
    let replace = p.bool("replace")?.unwrap_or(true);
    let dry_run = p.bool("dry_run")?.unwrap_or(false);
    let samples = params
        .get("samples")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= store::MAX_TAKES)
        .ok_or_else(|| {
            RpcError::invalid_params(tr!(
                "„samples“ muss 1 bis {max} Aufnahmen enthalten.",
                "\"samples\" must contain 1 to {max} recordings.",
                max = store::MAX_TAKES
            ))
        })?;
    let cfg = state.reload_config();
    modules::check(state.wakeword.service.module, &cfg)?;
    let mut pcms = Vec::new();
    for s in samples {
        let mut wrap = Map::new();
        wrap.insert("audio".into(), s.clone());
        let parsed = super::stt::parse(&Params::new(&wrap))?;
        let pcm = super::stt::decode(parsed.source)?;
        if pcm.len() > 10 * RATE as usize {
            return Err(RpcError::invalid_input(tr!(
                "Eine Aufnahme ist länger als 10 s.",
                "A recording is longer than 10 s."
            )));
        }
        pcms.push(pcm);
    }
    // A detector of its own for trimming: the live gate keeps its state.
    let env = emberwick_ort::environment(&emberwick_core::paths::ort_dll())
        .map_err(|e| RpcError::unavailable(e.to_string()))?;
    let models_dir = emberwick_core::paths::models_dir();
    let vad_path = emberwick_models::Package::by_id("vad")
        .and_then(|p| p.files.first())
        .map(|f| f.path(&models_dir))
        .unwrap_or_default();
    let mut vad = emberwick_speech::vad::SileroVad::load(&env, &vad_path)
        .map_err(|e| RpcError::unavailable(e.to_string()))?;
    let run = state.wakeword.service.run(
        KEY,
        || load_models(&cfg),
        |m| {
            pcms.iter()
                .map(|pcm| enroll::take(&mut m.features, &mut vad, pcm).map_err(RpcError::failed))
                .collect::<Result<Vec<_>, _>>()
        },
    )?;
    state.changed();
    let mut takes = run.value;
    // Takes that sound unlike the others, once there are at least three.
    let good: Vec<usize> = takes
        .iter()
        .enumerate()
        .filter(|(_, t)| t.is_ok())
        .map(|(i, _)| i)
        .collect();
    if good.len() >= 3 {
        let templates: Vec<Template> = good
            .iter()
            .map(|&i| {
                Template(
                    takes[i]
                        .as_ref()
                        .map(|t| t.raw.iter().map(matcher::normalize).collect())
                        .unwrap_or_default(),
                )
            })
            .collect();
        for (k, a) in matcher::agreement(&templates).into_iter().enumerate() {
            if a < 0.45
                && let Ok(t) = takes[good[k]].as_mut()
            {
                t.warnings.push(enroll::Warning::Different);
            }
        }
    }
    let report: Vec<Value> = takes
        .iter()
        .map(|t| match t {
            Ok(t) => json!({
                "ok": true,
                "speech_ms": t.speech_ms,
                "frames": t.raw.len(),
                "warnings": t.warnings.iter().map(|w| w.id()).collect::<Vec<_>>(),
                "messages": t.warnings.iter().map(|w| warning_text(*w)).collect::<Vec<_>>(),
            }),
            Err(p) => json!({ "ok": false, "problem": p.id(), "message": take_problem_text(*p) }),
        })
        .collect();
    let ok: Vec<StoredTake> = takes
        .into_iter()
        .filter_map(Result::ok)
        .map(|t| StoredTake {
            raw: t.raw,
            speech_ms: t.speech_ms,
        })
        .collect();
    let mut result = json!({
        "phrase": text,
        "takes": report,
        "check": length_json(&text),
        "stored": 0,
    });
    if dry_run {
        return Ok(result);
    }
    if ok.len() < samples.len() {
        return Err(RpcError::invalid_input(tr!(
            "Nicht alle Aufnahmen sind brauchbar; nichts wurde gespeichert.",
            "Not all recordings are usable; nothing was saved."
        ))
        .with_data(result));
    }
    let program = program_of(conn);
    let _guard = lock(&state.wakeword.enrollments);
    let mut all = state.wakeword.store.load();
    let existing = all
        .iter()
        .position(|e| e.program == program && e.phrase == norm);
    let total = match existing {
        Some(i) if !replace => {
            let e = &mut all[i];
            e.takes.extend(ok);
            let n = e.takes.len();
            if n > store::MAX_TAKES {
                e.takes.drain(..n - store::MAX_TAKES);
            }
            e.display = text.clone();
            e.takes.len()
        }
        _ => {
            if let Some(i) = existing {
                all.remove(i);
            }
            let n = ok.len();
            all.push(Enrollment {
                program: program.clone(),
                phrase: norm.clone(),
                display: text.clone(),
                created_ms: store::now_ms(),
                takes: ok,
            });
            n
        }
    };
    state.wakeword.store.save(&all).map_err(|e| {
        RpcError::failed(tr!(
            "Die Aufnahmen ließen sich nicht speichern: {e}",
            "The recordings couldn't be saved: {e}",
            e = e
        ))
    })?;
    info!("Weckwort „{text}“ für {program} angelernt ({total} Aufnahmen)");
    result["stored"] = json!(total);
    // Subscriptions of this phrase pick up the new templates.
    state.wakeword.reload_templates(&program, &norm);
    Ok(result)
}

impl WakeWord {
    fn templates(&self, program: &str, norm: &str) -> Option<(String, Vec<Template>)> {
        self.store
            .load()
            .into_iter()
            .find(|e| e.program == program && e.phrase == norm)
            .map(|e| {
                (
                    e.display,
                    e.takes
                        .iter()
                        .map(|t| Template(t.raw.iter().map(matcher::normalize).collect()))
                        .collect(),
                )
            })
    }

    fn reload_templates(&self, program: &str, norm: &str) {
        let templates = self.templates(program, norm).map(|(_, t)| t);
        let mut inner = lock(&self.inner);
        for s in inner
            .subs
            .iter_mut()
            .filter(|s| s.program == program && s.phrase == norm)
        {
            match &templates {
                Some(t) => s.templates = t.clone(),
                None => s.templates.clear(),
            }
        }
        inner.generation += 1;
        self.changed.notify_all();
    }
}

/// `wakeword.enrollments`: the phrases this program has recorded.
pub fn enrollments(conn: &Conn, state: &State) -> Result<Value, RpcError> {
    let program = program_of(conn);
    let list: Vec<Value> = state
        .wakeword
        .store
        .load()
        .into_iter()
        .filter(|e| e.program == program)
        .map(|e| {
            json!({
                "phrase": e.display,
                "normalized": e.phrase,
                "takes": e.takes.len(),
                "created_ms": e.created_ms,
                "speech_ms": e.takes.iter().map(|t| t.speech_ms).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({ "enrollments": list }))
}

/// `wakeword.delete {phrase?}`: removes the templates of one phrase or all of this program.
pub fn delete(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let only = match p.str("phrase")? {
        Some(_) => Some(phrase_param(&p)?.1),
        None => None,
    };
    let program = program_of(conn);
    let _guard = lock(&state.wakeword.enrollments);
    let mut all = state.wakeword.store.load();
    let before = all.len();
    let mut removed = Vec::new();
    all.retain(|e| {
        let gone = e.program == program && only.as_ref().is_none_or(|o| *o == e.phrase);
        if gone {
            removed.push(e.phrase.clone());
        }
        !gone
    });
    if all.len() != before {
        state.wakeword.store.save(&all).map_err(RpcError::failed)?;
    }
    for norm in &removed {
        state.wakeword.reload_templates(&program, norm);
    }
    info!(
        "Weckwort: {} Aufnahmen-Sätze von {program} gelöscht",
        removed.len()
    );
    Ok(json!({ "deleted": removed.len() }))
}

/// `wakeword.subscribe {phrase, sensitivity?|threshold?, only_on_ac?, test?}`.
pub fn subscribe(
    conn: &Arc<Conn>,
    state: &Arc<State>,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let (text, norm) = phrase_param(&p)?;
    let threshold = sensitivity(&p)?;
    let only_on_ac = p.bool("only_on_ac")?.unwrap_or(false);
    let test = p.bool("test")?.unwrap_or(false);
    let cfg = state.reload_config();
    modules::check(state.wakeword.service.module, &cfg)?;
    let program = program_of(conn);
    let Some((display, templates)) = state.wakeword.templates(&program, &norm) else {
        return Err(RpcError::new(
            code::NOT_FOUND,
            tr!(
                "Für „{phrase}“ gibt es noch keine Aufnahmen. Bitte das Weckwort zuerst aufnehmen.",
                "There are no recordings for \"{phrase}\" yet. Please record the wake word first.",
                phrase = text
            ),
        )
        .with_data(json!({ "phrase": text })));
    };
    let ww = &state.wakeword;
    let mut inner = lock(&ww.inner);
    let id = inner.next_sub;
    inner.next_sub += 1;
    let app = conn.app().name;
    inner.subs.push(Sub {
        id,
        conn: conn.clone(),
        program: program.clone(),
        app,
        phrase: norm,
        display: display.clone(),
        templates,
        threshold,
        only_on_ac,
        test,
    });
    inner.generation += 1;
    let start = !inner.running;
    inner.running = true;
    let listen = inner.listen;
    drop(inner);
    ww.changed.notify_all();
    if start {
        let s = state.clone();
        let spawned = std::thread::Builder::new()
            .name("wakeword".into())
            .spawn(move || listen_loop(&s));
        if let Err(e) = spawned {
            lock(&ww.inner).running = false;
            return Err(RpcError::failed(e.to_string()));
        }
    }
    info!(
        "Weckwort „{display}“ abonniert von {} (Schwelle {threshold}{}{})",
        program,
        if only_on_ac { ", nur am Netzteil" } else { "" },
        if test { ", Test" } else { "" }
    );
    let mut v = json!({
        "subscription": id,
        "phrase": display,
        "threshold": threshold,
    });
    v["listening"] = listen.json(None);
    Ok(v)
}

/// `wakeword.unsubscribe {subscription?}`: one or all subscriptions of this connection.
pub fn unsubscribe(
    conn: &Conn,
    state: &State,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let only = p.u32("subscription", 0..=u32::MAX)?;
    let mut inner = lock(&state.wakeword.inner);
    let before = inner.subs.len();
    inner
        .subs
        .retain(|s| !(s.conn.id == conn.id && only.is_none_or(|o| o == s.id)));
    let removed = before - inner.subs.len();
    inner.generation += 1;
    drop(inner);
    state.wakeword.changed.notify_all();
    Ok(json!({ "removed": removed }))
}

/// `wakeword.pause {ms?}` / `wakeword.resume`: the assistant holds the microphone. A
/// pause ends with `resume`, after `ms`, or when its connection closes.
pub fn pause(
    conn: &Conn,
    state: &State,
    params: &Map<String, Value>,
    on: bool,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let ms = if on {
        p.u32("ms", 100..=3_600_000)?
    } else {
        None
    };
    let mut inner = lock(&state.wakeword.inner);
    inner.pauses.retain(|x| x.conn != conn.id);
    if on {
        inner.pauses.push(Pause {
            conn: conn.id,
            until: ms.map(|ms| Instant::now() + Duration::from_millis(ms as u64)),
        });
    }
    inner.generation += 1;
    let paused = !inner.pauses.is_empty();
    drop(inner);
    state.wakeword.changed.notify_all();
    Ok(json!({ "paused": paused }))
}

/// `wakeword.take_audio {detection?, pre_ms?, max_ms?}`: the audio from `pre_ms` before
/// the end of the wake word up to now, once per detection and only within 10 s.
pub fn take_audio(
    conn: &Conn,
    state: &State,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let token = p.str("detection")?.map(str::to_string);
    let pre_ms = p.u32("pre_ms", 0..=MAX_PRE_MS)?.unwrap_or(1_000);
    let max_ms = p.u32("max_ms", 100..=MAX_TAKE_MS)?.unwrap_or(MAX_TAKE_MS);
    let program = program_of(conn);
    let ww = &state.wakeword;
    let (token, word_start, word_end) = {
        let mut inner = lock(&ww.inner);
        inner.detections.retain(|d| d.at.elapsed() < TAKE_WINDOW);
        let found = inner.detections.iter_mut().rev().find(|d| {
            d.program == program && !d.taken && token.as_ref().is_none_or(|t| *t == d.token)
        });
        let Some(d) = found else {
            return Err(RpcError::new(
                code::NOT_FOUND,
                tr!(
                    "Keine Erkennung, deren Aufnahme noch abgeholt werden kann (nur einmal und nur 10 s lang).",
                    "No detection whose audio can still be taken (only once and only for 10 s)."
                ),
            ));
        };
        d.taken = true;
        (d.token.clone(), d.word_start, d.word_end)
    };
    let ring = lock(&ww.ring);
    let from = word_end.saturating_sub(pre_ms as u64 * RATE / 1000);
    let to = ring.end_pos().min(word_end + max_ms as u64 * RATE / 1000);
    let (from, pcm) = ring.range_i16(from, to);
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for s in &pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    let start_ms = unix_ms(ring.time_of(from));
    let end_ms = unix_ms(ring.time_of(from + pcm.len() as u64));
    let word = (
        unix_ms(ring.time_of(word_start)),
        unix_ms(ring.time_of(word_end)),
    );
    drop(ring);
    Ok(json!({
        "detection": token,
        "pcm16_base64": base64::encode(&bytes),
        "sample_rate": RATE,
        "channels": 1,
        "start_ms": start_ms,
        "end_ms": end_ms,
        "word_start_ms": word.0,
        "word_end_ms": word.1,
    }))
}

/// `wakeword.feedback {detection, false_trigger}`: the subscriber's verdict, for the
/// statistics (the assistant closed without any input after a detection).
pub fn feedback(
    conn: &Conn,
    state: &State,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let token = p.str("detection")?.unwrap_or("").to_string();
    let false_trigger = p.bool("false_trigger")?.unwrap_or(true);
    let program = program_of(conn);
    let known = lock(&state.wakeword.inner)
        .recent
        .iter()
        .any(|r| r.token == token && r.program == program);
    if !known {
        return Err(RpcError::new(
            code::NOT_FOUND,
            tr!(
                "Unbekannte Erkennung „{token}“.",
                "Unknown detection \"{token}\".",
                token = token
            ),
        ));
    }
    state
        .wakeword
        .store
        .log(json!({ "time_ms": store::now_ms(), "detection": token, "false_trigger": false_trigger }))
        .map_err(RpcError::failed)?;
    if false_trigger {
        info!("Weckwort: Erkennung {token} war laut {program} wohl eine Fehlauslösung");
    }
    Ok(json!({ "recorded": true }))
}

/// `wakeword.stats {days?}`: detections per day of this program and how many it
/// reported as false triggers.
pub fn stats(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let days = Params::new(params).u32("days", 1..=90)?.unwrap_or(7);
    Ok(state.wakeword.store.stats(&program_of(conn), days))
}

/// Tells every subscriber how listening goes.
fn announce(subs: &[(Arc<Conn>, u32)], listen: Listen, message: Option<&str>) {
    let mut params = listen.json(message);
    for (conn, id) in subs {
        params["subscription"] = json!(id);
        conn.send(&rpc::notification(method::WAKEWORD_STATE, params.clone()));
    }
}

/// The listener thread: runs while there are subscriptions.
fn listen_loop(state: &Arc<State>) {
    let ww = &state.wakeword;
    let mut source: Option<(Box<dyn Send>, Receiver<source::Msg>)> = None;
    let mut detector: Option<Detector> = None;
    let mut session: Option<sensors::Session> = None;
    let mut seen_generation = u64::MAX;
    let mut last_poll: Option<Instant> = None;
    let (mut microphone_busy, mut on_battery) = (false, false);
    let mut ended = false;
    let mut retry_at: Option<Instant> = None;
    let mut last_idle_score = Instant::now();
    let mut events = Vec::new();
    info!("Weckwort: Zuhören beginnt");
    loop {
        // A look at the subscriptions.
        let (generation, paused, subs) = {
            let mut inner = lock(&ww.inner);
            let now = Instant::now();
            let before = inner.pauses.len();
            inner.pauses.retain(|p| p.until.is_none_or(|u| u > now));
            if inner.pauses.len() != before {
                inner.generation += 1;
            }
            if inner.subs.is_empty() {
                inner.running = false;
                inner.listen = Listen::Stopped;
                inner.detections.clear();
                break;
            }
            let subs: Vec<(u32, Arc<Conn>, bool, bool)> = inner
                .subs
                .iter()
                .map(|s| (s.id, s.conn.clone(), s.only_on_ac, s.test))
                .collect();
            (inner.generation, !inner.pauses.is_empty(), subs)
        };
        if generation != seen_generation {
            ended = false;
        }
        if ww.microphone && session.is_none() {
            session = Some(sensors::Session::start());
        }
        if last_poll.is_none_or(|t| t.elapsed() >= POLL) {
            last_poll = Some(Instant::now());
            on_battery = !ww.power.on_ac();
            microphone_busy = ww.microphone && sensors::microphone_busy();
        }
        let active: Vec<u32> = subs
            .iter()
            .filter(|(_, _, ac, _)| !(*ac && on_battery))
            .map(|(id, ..)| *id)
            .collect();
        let conditions = Conditions {
            paused,
            locked: session.as_ref().is_some_and(|s| s.locked()),
            screen_off: session.as_ref().is_some_and(|s| s.screen_off()),
            microphone_busy,
            on_battery,
        };
        let block = conditions.block(active.is_empty() && !subs.is_empty());
        let notify: Vec<(Arc<Conn>, u32)> =
            subs.iter().map(|(id, c, ..)| (c.clone(), *id)).collect();
        let want = block.is_none() && !ended && retry_at.is_none_or(|t| Instant::now() >= t);

        if want && source.is_none() {
            let cfg = state.reload_config();
            let warm = modules::check(ww.service.module, &cfg).and_then(|()| {
                ww.service
                    .run(KEY, || load_models(&cfg), |_| Ok(()))
                    .map(|_| ())
            });
            let (tx, rx) = channel();
            let started = warm.and_then(|()| (ww.source)(tx).map_err(RpcError::unavailable));
            match started {
                Ok(guard) => {
                    ww.service.set_busy(true);
                    let pos = {
                        let mut ring = lock(&ww.ring);
                        let pos = ring.end_pos();
                        ring.restart_at(pos);
                        pos
                    };
                    let d = ww.service.run(
                        KEY,
                        || load_models(&cfg),
                        |m| Ok(Detector::new(&mut m.vad, pos)),
                    );
                    match d {
                        Ok(run) => {
                            detector = Some(run.value);
                            source = Some((guard, rx));
                            seen_generation = u64::MAX;
                            retry_at = None;
                            set_listen(ww, Listen::Listening, &notify, None);
                        }
                        Err(e) => {
                            retry_at = Some(Instant::now() + Duration::from_secs(10));
                            set_listen(ww, Listen::Error, &notify, Some(&e.message));
                        }
                    }
                }
                Err(e) => {
                    warn!("Weckwort: Zuhören geht nicht: {}", e.message);
                    retry_at = Some(Instant::now() + Duration::from_secs(10));
                    set_listen(ww, Listen::Error, &notify, Some(&e.message));
                }
            }
        } else if !want && source.is_some() {
            source = None;
            detector = None;
            ww.service.set_busy(false);
            state.changed();
            let l = match (block, ended) {
                (Some(b), _) => Listen::Blocked(b),
                (None, true) => Listen::Ended,
                (None, false) => Listen::Stopped,
            };
            set_listen(ww, l, &notify, None);
        } else if !want
            && source.is_none()
            && let Some(b) = block
        {
            set_listen(ww, Listen::Blocked(b), &notify, None);
        }

        // Subscriptions changed: rebuild the matchers.
        if let Some(d) = detector.as_mut()
            && generation != seen_generation
        {
            seen_generation = generation;
            let inner = lock(&ww.inner);
            let specs = inner
                .subs
                .iter()
                .filter(|s| active.contains(&s.id) && !s.templates.is_empty())
                .map(|s| SubSpec {
                    id: s.id,
                    templates: s.templates.clone(),
                    threshold: s.threshold,
                    test: s.test,
                })
                .collect();
            d.set_subs(specs);
        }

        let Some((_, rx)) = source.as_ref() else {
            // Nothing to record: wait for a change (or the next poll).
            let inner = lock(&ww.inner);
            let _ = ww.changed.wait_timeout_while(inner, POLL, |i| {
                i.generation == generation && !i.subs.is_empty()
            });
            continue;
        };
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(source::Msg::Audio(mut chunk, captured)) => {
                // Take what else is queued, so a slow moment catches up in one go.
                while let Ok(source::Msg::Audio(more, t)) = rx.try_recv() {
                    chunk.extend_from_slice(&more);
                    let _ = t;
                }
                lock(&ww.ring).push(&chunk, captured);
                let Some(d) = detector.as_mut() else { continue };
                events.clear();
                let r = ww.service.run(
                    KEY,
                    || load_models(&state.config()),
                    |m| {
                        d.process(m, &ww.ring, &chunk, &mut events)
                            .map_err(RpcError::failed)
                    },
                );
                if let Err(e) = r {
                    warn!("Weckwort: Erkennung fehlgeschlagen: {}", e.message);
                    source = None;
                    detector = None;
                    ww.service.set_busy(false);
                    retry_at = Some(Instant::now() + Duration::from_secs(10));
                    set_listen(ww, Listen::Error, &notify, Some(&e.message));
                    continue;
                }
                let gate = d.gate_open();
                if !gate && last_idle_score.elapsed() >= IDLE_SCORE {
                    last_idle_score = Instant::now();
                    let level = level(&chunk);
                    for (id, conn, _, test) in &subs {
                        if *test {
                            conn.send(&rpc::notification(
                                method::WAKEWORD_SCORE,
                                json!({ "subscription": id, "confidence": 0.0, "gate": false, "level": level }),
                            ));
                        }
                    }
                }
                handle_events(state, &events, &chunk, gate);
            }
            Ok(source::Msg::Error(e)) => {
                warn!("Weckwort: Mikrofon: {e}");
                source = None;
                detector = None;
                ww.service.set_busy(false);
                retry_at = Some(Instant::now() + Duration::from_secs(5));
                set_listen(ww, Listen::Error, &notify, Some(&e));
            }
            Ok(source::Msg::Ended) => {
                ended = true;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                ended = true;
            }
        }
    }
    drop(source);
    drop(detector);
    drop(session);
    ww.service.set_busy(false);
    lock(&ww.ring).clear();
    state.changed();
    info!("Weckwort: Zuhören beendet (kein Abonnement)");
}

/// 0…1 on a dB scale from -60 to -10 dBFS, for the level bar of the test mode.
fn level(chunk: &[f32]) -> f32 {
    let rms = (chunk.iter().map(|x| x * x).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
    let db = 20.0 * rms.max(1e-9).log10();
    ((db + 60.0) / 50.0).clamp(0.0, 1.0)
}

fn set_listen(ww: &WakeWord, l: Listen, notify: &[(Arc<Conn>, u32)], message: Option<&str>) {
    let changed = {
        let mut inner = lock(&ww.inner);
        let changed = inner.listen != l;
        inner.listen = l;
        changed
    };
    if changed {
        match l {
            Listen::Listening => info!("Weckwort: Mikrofon hört zu"),
            Listen::Blocked(b) => info!("Weckwort: Zuhören pausiert ({})", b.id()),
            Listen::Error => warn!("Weckwort: Fehler: {}", message.unwrap_or("")),
            Listen::Ended | Listen::Stopped => info!("Weckwort: Zuhören angehalten"),
        }
        announce(notify, l, message);
    }
}

fn handle_events(state: &Arc<State>, events: &[Event], chunk: &[f32], gate: bool) {
    if events.is_empty() {
        return;
    }
    let ww = &state.wakeword;
    let level = level(chunk);
    let mut inner = lock(&ww.inner);
    let testing = inner.subs.iter().any(|s| s.test);
    for e in events {
        match *e {
            Event::Score {
                sub, confidence, ..
            } => {
                if let Some(s) = inner.subs.iter().find(|s| s.id == sub) {
                    s.conn.send(&rpc::notification(
                        method::WAKEWORD_SCORE,
                        json!({ "subscription": sub, "confidence": round3(confidence), "gate": gate, "level": level }),
                    ));
                }
            }
            Event::Detected {
                sub,
                confidence,
                word_start,
                word_end,
            } => {
                let Some(s) = inner.subs.iter().find(|s| s.id == sub) else {
                    continue;
                };
                // The settings page is testing: nothing else reacts meanwhile.
                if testing && !s.test {
                    continue;
                }
                let (conn, program, app, phrase, test) = (
                    s.conn.clone(),
                    s.program.clone(),
                    s.app.clone(),
                    s.display.clone(),
                    s.test,
                );
                let token = ww.token();
                let (word_end_ms, word_start_ms) = {
                    let ring = lock(&ww.ring);
                    (
                        unix_ms(ring.time_of(word_end)),
                        unix_ms(ring.time_of(word_start)),
                    )
                };
                let latency = store::now_ms().saturating_sub(word_end_ms);
                inner.detections.push_back(Detection {
                    token: token.clone(),
                    program: program.clone(),
                    at: Instant::now(),
                    word_start,
                    word_end,
                    taken: false,
                });
                if !test {
                    inner.recent.push_back(Recent {
                        token: token.clone(),
                        program: program.clone(),
                    });
                    while inner.recent.len() > RECENT {
                        inner.recent.pop_front();
                    }
                }
                conn.send(&rpc::notification(
                    method::WAKEWORD_DETECTED,
                    json!({
                        "subscription": sub,
                        "detection": token,
                        "phrase": phrase,
                        "confidence": round3(confidence),
                        "time_ms": word_end_ms,
                        "word_start_ms": word_start_ms,
                        "word_end_ms": word_end_ms,
                        "latency_ms": latency,
                        "test": test,
                    }),
                ));
                info!(
                    "Weckwort „{phrase}“ erkannt (Sicherheit {:.3}, {latency} ms nach dem Wortende){}",
                    confidence,
                    if test { ", Test" } else { "" }
                );
                if !test
                    && let Err(err) = ww.store.log(json!({
                        "time_ms": word_end_ms,
                        "program": program,
                        "app": app,
                        "phrase": phrase,
                        "confidence": round3(confidence),
                        "detection": token,
                    }))
                {
                    warn!("Weckwort: Protokoll nicht geschrieben: {err}");
                }
            }
        }
    }
}

fn round3(x: f32) -> f64 {
    (x as f64 * 1000.0).round() / 1000.0
}
