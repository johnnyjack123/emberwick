//! `wakeword.*`: listening for the user's wake words, for the programs the user lets
//! hear them (the assistant's background process, other apps).
//!
//! - **Phrases belong to the user.** `wakeword.add_samples` turns 3 recordings into
//!   templates (embeddings of openWakeWord's feature front end, no audio) of one phrase
//!   ([`store`]). Any program may record a new phrase; only the program it was
//!   recorded with and the runtime manager may record it again, change or delete it.
//!   Every phrase has its own sensitivity and statistics, and each is listened for on
//!   its own, so false triggers add up roughly per phrase.
//! - **Programs ask.** `wakeword.phrases` lists names and ids. To be told when a phrase
//!   is said (`wakeword.subscribe`) a program needs the user's consent, and a second
//!   one to get what is said after it (`wakeword.take_audio`). Both are asked through
//!   the runtime manager's dialog, kept per program (name and folder) and phrase, and
//!   taken back in the manager. The manager itself needs none.
//! - **Listening**: while at least one connection is subscribed, a thread records from
//!   the default microphone (only in the unlocked session with the screen on, while no
//!   other program records, and if asked only on mains power; [`sensors`]). Silero VAD
//!   gates the front end, and subsequence DTW compares it with the templates
//!   ([`detector`], [`matcher`]). A detection goes to the subscriber as
//!   `wakeword.detected`; `wakeword.take_audio` hands out the audio after the phrase once.
//! - Nothing is stored but the templates, the consents and a log of detections (time,
//!   confidence). The audio lives in a 14 s ring in memory while listening.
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
use emberwick_core::privacy::{self, Blocker, Microphone};
use emberwick_core::{info, tr, warn};
use emberwick_runtime_client::protocol::{base64, code, method};
use emberwick_runtime_client::wakeword as phrase;

use super::consent::{self, Subject, require_manager};
use super::index::registry::App;
use super::rpc::{self, Params, RpcError};
use super::server::Conn;
use super::service::Service;
use super::{State, modules, power};
use detector::{Detector, Event, Models, RATE, Ring, SubSpec};
use matcher::Template;
use sensors::{Block, Conditions};
use store::{Phrase, Recorder, Store, StoredTake};
pub use store::Grant;

/// The models' settings key in the [`Service`] (they have no variants).
const KEY: &str = "oww";
/// How long after a detection its audio can be taken.
const TAKE_WINDOW: Duration = Duration::from_secs(10);
const MAX_TAKE_MS: u32 = 10_000;
/// How long `take_audio` waits for the detector to settle where the phrase ended.
const REFINE_WAIT: Duration = Duration::from_millis(800);
/// Detections that can still get feedback (the assistant reports a false trigger
/// when it closes, which can be minutes later).
const RECENT: usize = 50;
/// Conditions that need a system call are looked at this often.
const POLL: Duration = Duration::from_secs(2);
/// Test subscriptions get a score this often while nobody speaks.
const IDLE_SCORE: Duration = Duration::from_millis(400);
/// From this [`matcher::similarity`] on, recording a phrase warns that it sounds like
/// another one: the lowest detection threshold, from where saying one phrase may fire
/// the other. On six of the spike's voices (`eval::similarity_between_phrases`) "Hey
/// Jarvis" and "Hey Pilo" stay at 0.34–0.44, while words that differ from them in one
/// sound ("Hey Travis", "Hey Kilo", "Pillow") reach 0.5–0.8.
pub const SIMILAR: f32 = 0.45;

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
    app: App,
    phrase_id: String,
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
    /// The subscription the detector ran the phrase's matcher under ([`leaders`]).
    group: u32,
    app: App,
    phrase_id: String,
    display: String,
    at: Instant,
    word_start: u64,
    /// Where the phrase is over: the detector's first estimate, then the settled one.
    phrase_end: u64,
    /// The detector still follows the match to settle `phrase_end`.
    refining: bool,
    taken: bool,
}

struct Recent {
    token: String,
    /// The programs told about it.
    apps: Vec<App>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Listen {
    Stopped,
    Listening,
    Blocked(Block),
    Error,
    /// Windows' privacy settings keep the microphone closed; the switch, if known.
    Denied(Option<Blocker>),
    Ended,
}

impl Listen {
    fn json(self, message: Option<&str>) -> Value {
        let (state, reason) = match self {
            Listen::Stopped => ("stopped", None),
            Listen::Listening => ("listening", None),
            Listen::Blocked(b) => ("paused", Some(b.id())),
            Listen::Error => ("error", None),
            Listen::Denied(_) => ("error", Some("microphone_denied")),
            Listen::Ended => ("stopped", Some("source_ended")),
        };
        let mut v = json!({ "state": state, "reason": reason });
        if let Listen::Denied(Some(b)) = self {
            v["blocker"] = json!(b.id());
        }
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
    /// Serialises changes to the phrases file.
    phrases: Mutex<()>,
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

/// For the log: the program as approvals know it.
fn program_label(app: &App) -> String {
    format!("„{}“ ({})", app.name, app.dir())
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
            phrases: Mutex::new(()),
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
        drop(inner);
        if self.microphone {
            v["microphone"] = microphone_json(privacy::microphone());
        }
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

    /// Ends the subscriptions of `phrase_id` (of `only` those programs, or all) and
    /// tells their clients why.
    fn end_subscriptions(&self, phrase_id: &str, only: Option<&[App]>, reason: &str) {
        let mut ended = Vec::new();
        {
            let mut inner = lock(&self.inner);
            inner.subs.retain(|s| {
                let hit = s.phrase_id == phrase_id
                    && only.is_none_or(|apps| apps.iter().any(|a| a.same(&s.app)));
                if hit {
                    ended.push((s.conn.clone(), s.id));
                }
                !hit
            });
            if !ended.is_empty() {
                inner.generation += 1;
            }
        }
        if ended.is_empty() {
            return;
        }
        self.changed.notify_all();
        info!("Weckwort: {} Abonnement(s) beendet ({reason})", ended.len());
        for (conn, id) in ended {
            conn.send(&rpc::notification(
                method::WAKEWORD_STATE,
                json!({ "subscription": id, "state": "stopped", "reason": reason }),
            ));
        }
    }

    /// Running subscriptions of `p` follow its recordings and sensitivity.
    fn refresh_subscriptions(&self, p: &Phrase) {
        let templates = p.templates();
        let mut inner = lock(&self.inner);
        for s in inner.subs.iter_mut().filter(|s| s.phrase_id == p.id) {
            s.templates = templates.clone();
            s.threshold = threshold(p.sensitivity);
            s.display = p.display.clone();
        }
        inner.generation += 1;
        self.changed.notify_all();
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

fn not_found() -> RpcError {
    RpcError::new(
        code::NOT_FOUND,
        tr!(
            "Dieses Weckwort gibt es nicht (mehr).",
            "This wake word doesn't exist (any more)."
        ),
    )
}

/// The program may change the phrase: it recorded it, or it is the runtime manager.
fn may_edit(conn: &Conn, p: &Phrase) -> bool {
    consent::is_manager_app(conn) || p.recorded_by.as_ref().is_some_and(|r| r.is(&conn.app()))
}

fn not_editable(p: &Phrase) -> RpcError {
    RpcError::new(
        code::NOT_APPROVED,
        tr!(
            "„{phrase}“ wurde mit einem anderen Programm aufgenommen. Ändern lässt es sich dort oder in der {name}-Verwaltung.",
            "\"{phrase}\" was recorded with another program. It can be changed there or in the {name} manager.",
            phrase = p.display,
            name = emberwick_core::app::RUNTIME_DISPLAY_NAME
        ),
    )
}

/// The phrase a request means: `id`, or else the text of `phrase`.
fn position(all: &[Phrase], p: &Params) -> Result<usize, RpcError> {
    if let Some(id) = p.str("id")? {
        return all.iter().position(|x| x.id == id).ok_or_else(not_found);
    }
    if p.str("phrase")?.is_none() {
        return Err(RpcError::invalid_params(tr!(
            "„id“ fehlt.",
            "\"id\" is missing."
        )));
    }
    let (_, norm) = phrase_param(p)?;
    all.iter().position(|x| x.phrase == norm).ok_or_else(not_found)
}

fn sensitivity_param(p: &Params) -> Result<Option<WakeSensitivity>, RpcError> {
    match p.str("sensitivity")? {
        None => Ok(None),
        Some(s) => store::sensitivity_of(s).map(Some).ok_or_else(|| {
            RpcError::invalid_params(tr!(
                "Unbekannte Empfindlichkeit „{s}“ (sensitive, normal, strict).",
                "Unknown sensitivity \"{s}\" (sensitive, normal, strict).",
                s = s
            ))
        }),
    }
}

fn consents_json(conn: &Conn, p: &Phrase) -> Value {
    let manager = consent::is_manager_app(conn);
    let app = conn.app();
    json!({
        "notify": manager || p.allows(&app, Grant::Notify),
        "audio": manager || p.allows(&app, Grant::Audio),
    })
}

/// What a program that may change the phrase sees beyond name and id.
fn details(p: &Phrase) -> Value {
    json!({
        "sensitivity": p.sensitivity.as_str(),
        "threshold": round3(threshold(p.sensitivity)),
        "takes": p.takes.len(),
        "speech_ms": p.takes.iter().map(|t| t.speech_ms).collect::<Vec<_>>(),
        "created_ms": p.created_ms,
    })
}

/// `wakeword.phrases`: the user's wake words, names and ids; with details for those the
/// program may change, and what it may do with each.
pub fn phrases(conn: &Conn, state: &State) -> Result<Value, RpcError> {
    let list: Vec<Value> = state
        .wakeword
        .store
        .load()
        .iter()
        .map(|p| {
            let editable = may_edit(conn, p);
            let mut v = json!({
                "id": p.id,
                "phrase": p.display,
                "editable": editable,
                "consents": consents_json(conn, p),
            });
            if editable {
                v["details"] = details(p);
            }
            v
        })
        .collect();
    Ok(json!({ "phrases": list }))
}

/// Other phrases the new recordings sound like, most alike first.
fn similar_to(templates: &[Template], others: &[Phrase], skip: Option<&str>) -> Vec<(String, String, f32)> {
    let mut out: Vec<(String, String, f32)> = others
        .iter()
        .filter(|p| skip != Some(p.id.as_str()))
        .filter_map(|p| {
            let s = matcher::similarity(templates, &p.templates());
            (s >= SIMILAR).then(|| (p.id.clone(), p.display.clone(), s))
        })
        .collect();
    out.sort_by(|a, b| b.2.total_cmp(&a.2));
    out
}

fn similar_message(similar: &[(String, String, f32)]) -> Option<String> {
    let names: Vec<String> = similar
        .iter()
        .map(|(_, n, _)| tr!("„{n}“", "\"{n}\"", n = n))
        .collect();
    (!names.is_empty()).then(|| {
        tr!(
            "Klingt ähnlich wie {names}. Beide werden getrennt erkannt: Sagst du das eine, kann das andere mit auslösen. Eine deutlicher andere Phrase ist sicherer.",
            "Sounds similar to {names}. Each is listened for on its own: saying one may also trigger the other. A clearly different phrase is safer.",
            names = names.join(", ")
        )
    })
}

/// `wakeword.add_samples {phrase | id, samples: [audio…], replace?, dry_run?,
/// sensitivity?}`: records a new phrase of the user, or again one the program may change.
pub fn add_samples(
    conn: &Conn,
    state: &State,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let existing = state.wakeword.store.load();
    let target = if p.str("id")?.is_some() {
        Some(position(&existing, &p)?)
    } else {
        let (_, norm) = phrase_param(&p)?;
        existing.iter().position(|x| x.phrase == norm)
    };
    if let Some(i) = target
        && !may_edit(conn, &existing[i])
    {
        return Err(not_editable(&existing[i]));
    }
    // Recording again by id keeps the phrase: another text would be another phrase.
    let (text, norm) = match target {
        Some(i) if p.str("id")?.is_some() => (existing[i].display.clone(), existing[i].phrase.clone()),
        _ => phrase_param(&p)?,
    };
    let sensitivity = sensitivity_param(&p)?;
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
    let template = |t: &enroll::Take| {
        Template::new(t.raw.iter().map(matcher::normalize).collect(), Some(t.end_frame))
    };
    let good: Vec<usize> = takes
        .iter()
        .enumerate()
        .filter(|(_, t)| t.is_ok())
        .map(|(i, _)| i)
        .collect();
    let templates: Vec<Template> = good
        .iter()
        .filter_map(|&i| takes[i].as_ref().ok().map(template))
        .collect();
    // Takes that sound unlike the others, once there are at least three.
    if good.len() >= 3 {
        for (k, a) in matcher::agreement(&templates).into_iter().enumerate() {
            if a < 0.45
                && let Ok(t) = takes[good[k]].as_mut()
            {
                t.warnings.push(enroll::Warning::Different);
            }
        }
    }
    let similar = similar_to(&templates, &existing, target.map(|i| existing[i].id.as_str()));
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
            end_frame: Some(t.end_frame),
            raw: t.raw,
            speech_ms: t.speech_ms,
        })
        .collect();
    let mut result = json!({
        "id": target.map(|i| existing[i].id.clone()),
        "phrase": text,
        "takes": report,
        "check": length_json(&text),
        "similar": similar.iter().map(|(id, name, s)| json!({
            "id": id, "phrase": name, "similarity": round3(*s),
        })).collect::<Vec<_>>(),
        "similar_message": similar_message(&similar),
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
    let ww = &state.wakeword;
    let _guard = lock(&ww.phrases);
    // Read again: another program may have changed the phrases meanwhile.
    let mut all = ww.store.load();
    let app = conn.app();
    let i = match all.iter().position(|x| x.phrase == norm) {
        Some(i) if !may_edit(conn, &all[i]) => return Err(not_editable(&all[i])),
        Some(i) => {
            let e = &mut all[i];
            if replace {
                e.takes = ok;
            } else {
                e.takes.extend(ok);
                let n = e.takes.len();
                if n > store::MAX_TAKES {
                    e.takes.drain(..n - store::MAX_TAKES);
                }
            }
            e.display = text.clone();
            i
        }
        None => {
            all.push(Phrase {
                id: store::new_id(&norm),
                phrase: norm.clone(),
                display: text.clone(),
                sensitivity: WakeSensitivity::Normal,
                created_ms: store::now_ms(),
                recorded_by: Some(Recorder::of(&app)),
                takes: ok,
                apps: Vec::new(),
            });
            all.len() - 1
        }
    };
    if let Some(s) = sensitivity {
        all[i].sensitivity = s;
    }
    ww.store.save(&all).map_err(|e| {
        RpcError::failed(tr!(
            "Die Aufnahmen ließen sich nicht speichern: {e}",
            "The recordings couldn't be saved: {e}",
            e = e
        ))
    })?;
    let saved = &all[i];
    info!(
        "Weckwort „{text}“ ({}) mit {} aufgenommen ({} Aufnahmen)",
        saved.id,
        program_label(&app),
        saved.takes.len()
    );
    result["id"] = json!(saved.id);
    result["stored"] = json!(saved.takes.len());
    result["details"] = details(saved);
    ww.refresh_subscriptions(saved);
    Ok(result)
}

/// `wakeword.update {id, sensitivity}`: changes a phrase the program may change.
pub fn update(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let sensitivity = sensitivity_param(&p)?;
    let ww = &state.wakeword;
    let _guard = lock(&ww.phrases);
    let mut all = ww.store.load();
    let i = position(&all, &p)?;
    if !may_edit(conn, &all[i]) {
        return Err(not_editable(&all[i]));
    }
    if let Some(s) = sensitivity {
        all[i].sensitivity = s;
    }
    ww.store.save(&all).map_err(RpcError::failed)?;
    info!(
        "Weckwort „{}“: Empfindlichkeit {}",
        all[i].display,
        all[i].sensitivity.as_str()
    );
    ww.refresh_subscriptions(&all[i]);
    Ok(json!({ "id": all[i].id, "details": details(&all[i]) }))
}

/// `wakeword.delete {id}`: removes a phrase the program may change, with its consents.
/// Its subscriptions end.
pub fn delete(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let ww = &state.wakeword;
    let gone = {
        let _guard = lock(&ww.phrases);
        let mut all = ww.store.load();
        let i = position(&all, &p)?;
        if !may_edit(conn, &all[i]) {
            return Err(not_editable(&all[i]));
        }
        let gone = all.remove(i);
        ww.store.save(&all).map_err(RpcError::failed)?;
        gone
    };
    info!(
        "Weckwort „{}“ ({}) gelöscht von {}",
        gone.display,
        gone.id,
        program_label(&conn.app())
    );
    ww.end_subscriptions(&gone.id, None, "deleted");
    Ok(json!({ "deleted": 1, "id": gone.id }))
}

/// What a program may do with a phrase after asking.
struct Allowed {
    phrase: Phrase,
    notify: bool,
    audio: bool,
}

/// Makes sure the program behind `conn` may be told about the phrase, and if `audio`
/// also hear what follows it: asks the user for what it lacks unless `ask` is false.
/// Without being told the request fails; a refused audio consent only shows in
/// [`Allowed::audio`].
fn ensure_consents(
    conn: &Conn,
    state: &State,
    p: &Params,
    audio: bool,
    ask: bool,
) -> Result<Allowed, RpcError> {
    let ww = &state.wakeword;
    let current = |id: Option<&str>| -> Result<Phrase, RpcError> {
        let all = ww.store.load();
        let i = match id {
            Some(id) => all.iter().position(|x| x.id == id).ok_or_else(not_found)?,
            None => position(&all, p)?,
        };
        Ok(all[i].clone())
    };
    let mut phrase = current(None)?;
    if consent::is_manager_app(conn) {
        return Ok(Allowed {
            phrase,
            notify: true,
            audio: true,
        });
    }
    let app = conn.app();
    let wanted: &[Grant] = if audio { &Grant::ALL } else { &[Grant::Notify] };
    let mut audio_ok = phrase.allows(&app, Grant::Audio);
    for &g in wanted {
        if phrase.allows(&app, g) {
            continue;
        }
        if !ask {
            if g == Grant::Notify {
                return Err(RpcError::new(
                    code::NOT_APPROVED,
                    tr!(
                        "„{phrase}“ ist für dieses Programm nicht freigegeben.",
                        "\"{phrase}\" isn't shared with this program.",
                        phrase = phrase.display
                    ),
                ));
            }
            continue;
        }
        let subject = Subject::WakeWord {
            id: phrase.id.clone(),
            phrase: phrase.display.clone(),
            grant: g,
        };
        match consent::ask_user(&state.consents, conn, &subject) {
            Ok(via) => {
                let guard = lock(&ww.phrases);
                let mut all = ww.store.load();
                let Some(x) = all.iter_mut().find(|x| x.id == phrase.id) else {
                    return Err(not_found());
                };
                if x.grant(&app, g, via, emberwick_core::time::now_ms() as i64) {
                    ww.store.save(&all).map_err(RpcError::failed)?;
                    info!(
                        "Weckwort „{}“ für {} freigegeben ({})",
                        phrase.display,
                        program_label(&app),
                        g.as_str()
                    );
                }
                drop(guard);
                phrase = current(Some(&phrase.id))?;
                if g == Grant::Audio {
                    audio_ok = true;
                }
            }
            Err(e) if g == Grant::Notify => return Err(e),
            Err(e) => info!("Weckwort „{}“: Ton nicht freigegeben ({})", phrase.display, e.message),
        }
    }
    Ok(Allowed {
        notify: phrase.allows(&app, Grant::Notify),
        audio: audio_ok && phrase.allows(&app, Grant::Audio),
        phrase,
    })
}

/// `wakeword.request {id, audio?}`: asks the user for what the program lacks, without
/// listening yet (a settings page, when the user turns the wake word on). Waits while
/// the user decides.
pub fn request(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let audio = p.bool("audio")?.unwrap_or(false);
    let a = ensure_consents(conn, state, &p, audio, true)?;
    Ok(json!({
        "id": a.phrase.id,
        "phrase": a.phrase.display,
        "consents": { "notify": a.notify, "audio": a.audio },
    }))
}

/// `wakeword.subscribe {id, audio?, ask?, only_on_ac?, test?}`: listens for one of the
/// user's phrases for this connection. Asks for consent first unless `ask` is false.
pub fn subscribe(
    conn: &Arc<Conn>,
    state: &Arc<State>,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let only_on_ac = p.bool("only_on_ac")?.unwrap_or(false);
    let test = p.bool("test")?.unwrap_or(false);
    let audio = p.bool("audio")?.unwrap_or(false);
    let ask = p.bool("ask")?.unwrap_or(true);
    let cfg = state.reload_config();
    modules::check(state.wakeword.service.module, &cfg)?;
    {
        // The live test silences every other subscription: only for whoever may
        // change the phrase.
        let all = state.wakeword.store.load();
        let i = position(&all, &p)?;
        if test && !may_edit(conn, &all[i]) {
            return Err(not_editable(&all[i]));
        }
    }
    let a = ensure_consents(conn, state, &p, audio, ask)?;
    let phrase = a.phrase;
    let templates = phrase.templates();
    let threshold = threshold(phrase.sensitivity);
    let ww = &state.wakeword;
    let mut inner = lock(&ww.inner);
    // Asking can take minutes; a client that left meanwhile gets nothing.
    if !conn.is_open() {
        return Err(RpcError::failed("Verbindung geschlossen"));
    }
    let id = inner.next_sub;
    inner.next_sub += 1;
    let app = conn.app();
    inner.subs.push(Sub {
        id,
        conn: conn.clone(),
        app: app.clone(),
        phrase_id: phrase.id.clone(),
        display: phrase.display.clone(),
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
        "Weckwort „{}“ abonniert von {} (Schwelle {threshold}{}{}{})",
        phrase.display,
        program_label(&app),
        if a.audio { ", mit Ton" } else { "" },
        if only_on_ac { ", nur am Netzteil" } else { "" },
        if test { ", Test" } else { "" }
    );
    let mut v = json!({
        "subscription": id,
        "id": phrase.id,
        "phrase": phrase.display,
        "threshold": round3(threshold),
        "sensitivity": phrase.sensitivity.as_str(),
        "consents": { "notify": a.notify, "audio": a.audio },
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

/// `wakeword.take_audio {detection?, max_ms?}`: what was said after the phrase, from
/// where it ended up to now, once per detection and only within 10 s. Needs the
/// user's consent to the audio, which is never asked for here.
pub fn take_audio(
    conn: &Conn,
    state: &State,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let token = p.str("detection")?.map(str::to_string);
    let max_ms = p.u32("max_ms", 100..=MAX_TAKE_MS)?.unwrap_or(MAX_TAKE_MS);
    let app = conn.app();
    let ww = &state.wakeword;
    let pick = |d: &Detection| {
        d.app.same(&app) && !d.taken && token.as_ref().is_none_or(|t| *t == d.token)
    };
    let (token, phrase_id, display) = {
        let mut inner = lock(&ww.inner);
        inner.detections.retain(|d| d.at.elapsed() < TAKE_WINDOW);
        let Some(d) = inner.detections.iter().rev().find(|d| pick(d)) else {
            return Err(RpcError::new(
                code::NOT_FOUND,
                tr!(
                    "Keine Erkennung, deren Aufnahme noch abgeholt werden kann (nur einmal und nur 10 s lang).",
                    "No detection whose audio can still be taken (only once and only for 10 s)."
                ),
            ));
        };
        (d.token.clone(), d.phrase_id.clone(), d.display.clone())
    };
    let allowed = consent::is_manager_app(conn)
        || ww
            .store
            .load()
            .iter()
            .find(|x| x.id == phrase_id)
            .is_some_and(|x| x.allows(&app, Grant::Audio));
    if !allowed {
        return Err(RpcError::new(
            code::NOT_APPROVED,
            tr!(
                "Was nach „{phrase}“ gesagt wird, ist für dieses Programm nicht freigegeben.",
                "What is said after \"{phrase}\" isn't shared with this program.",
                phrase = display
            ),
        ));
    }
    // The detector follows the match a little longer to settle where the phrase ended.
    let (word_start, phrase_end) = {
        let inner = lock(&ww.inner);
        let (mut inner, _) = ww
            .changed
            .wait_timeout_while(inner, REFINE_WAIT, |i| {
                i.detections.iter().any(|d| d.token == token && d.refining)
            })
            .unwrap_or_else(PoisonError::into_inner);
        let Some(d) = inner
            .detections
            .iter_mut()
            .find(|d| d.token == token && d.app.same(&app) && !d.taken)
        else {
            return Err(RpcError::new(code::NOT_FOUND, tr!("Schon abgeholt.", "Already taken.")));
        };
        d.taken = true;
        (d.word_start, d.phrase_end)
    };
    let ring = lock(&ww.ring);
    let to = ring.end_pos().min(phrase_end + max_ms as u64 * RATE / 1000);
    let (from, pcm) = ring.range_i16(phrase_end, to);
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for s in &pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    let start_ms = unix_ms(ring.time_of(from));
    let end_ms = unix_ms(ring.time_of(from + pcm.len() as u64));
    let word = (
        unix_ms(ring.time_of(word_start)),
        unix_ms(ring.time_of(phrase_end)),
    );
    drop(ring);
    Ok(json!({
        "detection": token,
        "id": phrase_id,
        "phrase": display,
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
    let app = conn.app();
    let known = lock(&state.wakeword.inner)
        .recent
        .iter()
        .any(|r| r.token == token && r.apps.iter().any(|a| a.same(&app)));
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
        info!(
            "Weckwort: Erkennung {token} war laut {} wohl eine Fehlauslösung",
            program_label(&app)
        );
    }
    Ok(json!({ "recorded": true }))
}

/// `wakeword.stats {id, days?}`: detections of a phrase per day and how many its
/// programs reported as false triggers. For the program that may change it and those
/// told about it.
pub fn stats(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let days = p.u32("days", 1..=90)?.unwrap_or(7);
    let all = state.wakeword.store.load();
    let phrase = &all[position(&all, &p)?];
    if !may_edit(conn, phrase) && !phrase.allows(&conn.app(), Grant::Notify) {
        return Err(not_editable(phrase));
    }
    Ok(state.wakeword.store.stats(phrase, days))
}

// ---------------------------------------------------------------------------
// For the runtime manager
// ---------------------------------------------------------------------------

/// `runtime.wakeword.list`: every phrase with who recorded it, the programs it is
/// shared with (and whether they listen now) and the last week's detections.
pub fn manager_list(conn: &Conn, state: &State) -> Result<Value, RpcError> {
    require_manager(conn)?;
    let ww = &state.wakeword;
    let all = ww.store.load();
    let listening: Vec<(String, App)> = lock(&ww.inner)
        .subs
        .iter()
        .map(|s| (s.phrase_id.clone(), s.app.clone()))
        .collect();
    let list: Vec<Value> = all
        .iter()
        .map(|p| {
            let stats = ww.store.stats(p, 7);
            let mut v = json!({
                "id": p.id,
                "phrase": p.display,
                "recorded_by": p.recorded_by.as_ref().map(Recorder::to_json),
                "details": details(p),
                "detections_7d": stats["detections"],
                "false_triggers_7d": stats["false_triggers"],
            });
            v["apps"] = json!(p.apps.iter().map(|a| json!({
                "name": a.app.name,
                "exe": a.app.exe,
                "dir": a.app.dir(),
                "approved_ms": a.approved_ms,
                "via": a.via,
                "consents": a.grants.iter().map(|g| g.as_str()).collect::<Vec<_>>(),
                "listening": listening.iter().any(|(id, x)| *id == p.id && x.same(&a.app)),
            })).collect::<Vec<_>>());
            v
        })
        .collect();
    Ok(json!({ "phrases": list }))
}

/// `runtime.wakeword.revoke {id, app?, consent?}`: takes back what one program (or
/// every one) may do with a phrase; only the audio with `consent: "audio"`. Programs
/// that may no longer be told stop listening.
pub fn manager_revoke(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    require_manager(conn)?;
    let p = Params::new(params);
    let grant = match p.str("consent")? {
        None => None,
        Some(g) => Some(Grant::parse(g).ok_or_else(|| {
            RpcError::invalid_params(tr!(
                "„consent“ ist „notify“ oder „audio“, nicht „{g}“.",
                "\"consent\" is \"notify\" or \"audio\", not \"{g}\".",
                g = g
            ))
        })?),
    };
    let app = match params.get("app") {
        None | Some(Value::Null) => None,
        Some(v) => Some(App::from_json(v).ok_or_else(|| {
            RpcError::invalid_params(tr!(
                "„app“ braucht „name“ und „exe“.",
                "\"app\" needs \"name\" and \"exe\"."
            ))
        })?),
    };
    let ww = &state.wakeword;
    let (id, display, lost) = {
        let _guard = lock(&ww.phrases);
        let mut all = ww.store.load();
        let i = position(&all, &p)?;
        let lost = all[i].revoke(app.as_ref(), grant);
        if !lost.is_empty() {
            ww.store.save(&all).map_err(RpcError::failed)?;
        }
        (all[i].id.clone(), all[i].display.clone(), lost)
    };
    info!(
        "Verwaltung: Weckwort „{display}“ für {} Programm(e) entzogen ({})",
        lost.len(),
        grant.map_or("alles", Grant::as_str)
    );
    if grant != Some(Grant::Audio) {
        ww.end_subscriptions(&id, Some(&lost), "revoked");
    }
    Ok(json!({ "id": id, "revoked": lost.len() }))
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

        let blocked = if want && source.is_none() && ww.microphone {
            privacy::microphone().blocker()
        } else {
            None
        };
        if let Some(b) = blocked {
            // Checked again in 10 s: the user may switch it on meanwhile.
            retry_at = Some(Instant::now() + Duration::from_secs(10));
            set_listen(ww, Listen::Denied(Some(b)), &notify, Some(&b.message()));
        } else if want && source.is_none() {
            let cfg = state.reload_config();
            let warm = modules::check(ww.service.module, &cfg).and_then(|()| {
                ww.service
                    .run(KEY, || load_models(&cfg), |_| Ok(()))
                    .map(|_| ())
            });
            let (tx, rx) = channel();
            let mut denied = false;
            let started = warm.and_then(|()| {
                (ww.source)(tx).map_err(|f| {
                    denied = f.denied;
                    RpcError::unavailable(f.message)
                })
            });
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
                    let l = if denied { Listen::Denied(None) } else { Listen::Error };
                    set_listen(ww, l, &notify, Some(&e.message));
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
            let specs = leaders(&lock(&ww.inner).subs, &active);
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
                handle_events(state, &events, &chunk, gate, &active);
            }
            Ok(source::Msg::Error(e)) => {
                warn!("Weckwort: Mikrofon: {}", e.message);
                source = None;
                detector = None;
                ww.service.set_busy(false);
                retry_at = Some(Instant::now() + Duration::from_secs(5));
                let l = if e.denied { Listen::Denied(None) } else { Listen::Error };
                set_listen(ww, l, &notify, Some(&e.message));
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

/// For `runtime.status`: `{"access":"allowed"|"ask"|"blocked","blocker":…}`.
fn microphone_json(m: Microphone) -> Value {
    json!({ "access": m.id(), "blocker": m.blocker().map(Blocker::id) })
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
            Listen::Denied(_) => warn!(
                "Weckwort: Mikrofon in den Datenschutzeinstellungen gesperrt: {}",
                message.unwrap_or("")
            ),
            Listen::Ended | Listen::Stopped => info!("Weckwort: Zuhören angehalten"),
        }
        announce(notify, l, message);
    }
}

/// One matcher per phrase (and test mode), however many programs listen for it: the
/// detector runs it under the id of the first subscription ([`leaders`]), and a
/// detection goes to every subscription of that phrase. So a phrase costs the same and
/// triggers falsely the same for one program as for several.
fn leaders(subs: &[Sub], active: &[u32]) -> Vec<SubSpec> {
    let mut specs: Vec<SubSpec> = Vec::new();
    let mut seen: Vec<(&str, bool)> = Vec::new();
    for s in subs
        .iter()
        .filter(|s| active.contains(&s.id) && !s.templates.is_empty())
    {
        if seen.contains(&(s.phrase_id.as_str(), s.test)) {
            continue;
        }
        seen.push((s.phrase_id.as_str(), s.test));
        specs.push(SubSpec {
            id: s.id,
            templates: s.templates.clone(),
            threshold: s.threshold,
            test: s.test,
        });
    }
    specs
}

/// The subscriptions a detector event of `leader` is for.
fn followers<'a>(subs: &'a [Sub], leader: u32, active: &[u32]) -> Vec<&'a Sub> {
    let Some(lead) = subs.iter().find(|s| s.id == leader) else {
        return Vec::new();
    };
    subs.iter()
        .filter(|s| s.phrase_id == lead.phrase_id && s.test == lead.test && active.contains(&s.id))
        .collect()
}

fn handle_events(state: &Arc<State>, events: &[Event], chunk: &[f32], gate: bool, active: &[u32]) {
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
                for s in followers(&inner.subs, sub, active) {
                    s.conn.send(&rpc::notification(
                        method::WAKEWORD_SCORE,
                        json!({ "subscription": s.id, "confidence": round3(confidence), "gate": gate, "level": level }),
                    ));
                }
            }
            Event::PhraseEnd { sub, phrase_end } => {
                for d in inner
                    .detections
                    .iter_mut()
                    .filter(|d| d.group == sub && d.refining)
                {
                    d.refining = false;
                    if !d.taken {
                        d.phrase_end = phrase_end;
                    }
                }
                ww.changed.notify_all();
            }
            Event::Detected {
                sub,
                confidence,
                word_start,
                word_end,
                phrase_end,
            } => {
                let targets: Vec<(Arc<Conn>, u32, App, String, String, bool)> =
                    followers(&inner.subs, sub, active)
                        .into_iter()
                        .map(|s| {
                            (s.conn.clone(), s.id, s.app.clone(), s.phrase_id.clone(), s.display.clone(), s.test)
                        })
                        .collect();
                let Some((_, _, _, phrase_id, display, test)) = targets.first().cloned() else {
                    continue;
                };
                // The settings page is testing: nothing else reacts meanwhile.
                if testing && !test {
                    continue;
                }
                let token = ww.token();
                let (time_ms, word_start_ms, phrase_end_ms) = {
                    let ring = lock(&ww.ring);
                    (
                        unix_ms(ring.time_of(word_end)),
                        unix_ms(ring.time_of(word_start)),
                        unix_ms(ring.time_of(phrase_end)),
                    )
                };
                let latency = store::now_ms().saturating_sub(phrase_end_ms);
                for (conn, id, app, ..) in &targets {
                    inner.detections.push_back(Detection {
                        token: token.clone(),
                        group: sub,
                        app: app.clone(),
                        phrase_id: phrase_id.clone(),
                        display: display.clone(),
                        at: Instant::now(),
                        word_start,
                        phrase_end,
                        refining: true,
                        taken: false,
                    });
                    conn.send(&rpc::notification(
                        method::WAKEWORD_DETECTED,
                        json!({
                            "subscription": id,
                            "detection": token,
                            "id": phrase_id,
                            "phrase": display,
                            "confidence": round3(confidence),
                            "time_ms": time_ms,
                            "word_start_ms": word_start_ms,
                            "word_end_ms": phrase_end_ms,
                            "latency_ms": latency,
                            "test": test,
                        }),
                    ));
                }
                if !test {
                    inner.recent.push_back(Recent {
                        token: token.clone(),
                        apps: targets.iter().map(|t| t.2.clone()).collect(),
                    });
                    while inner.recent.len() > RECENT {
                        inner.recent.pop_front();
                    }
                }
                let names: Vec<String> = targets.iter().map(|t| program_label(&t.2)).collect();
                info!(
                    "Weckwort „{display}“ erkannt für {} (Sicherheit {:.3}, {latency} ms nach dem Ende der Phrase){}",
                    names.join(", "),
                    confidence,
                    if test { ", Test" } else { "" }
                );
                if !test
                    && let Err(err) = ww.store.log(json!({
                        "time_ms": time_ms,
                        "phrase_id": phrase_id,
                        "phrase": display,
                        "apps": targets.iter().map(|t| t.2.name.clone()).collect::<Vec<_>>(),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Far from the corpus mean that normalising takes off, so it stays this direction.
    fn unit(i: usize) -> [f32; features::DIM] {
        let mut v = [0f32; features::DIM];
        v[i % features::DIM] = 1000.0;
        v
    }

    /// A phrase of three identical takes over the frames `frames`.
    fn phrase(id: &str, name: &str, frames: &[usize]) -> Phrase {
        Phrase {
            id: id.into(),
            phrase: phrase::normalize(name),
            display: name.into(),
            sensitivity: WakeSensitivity::Normal,
            created_ms: 0,
            recorded_by: None,
            takes: (0..3)
                .map(|_| StoredTake {
                    raw: frames.iter().map(|&i| unit(i)).collect(),
                    end_frame: None,
                    speech_ms: 600,
                })
                .collect(),
            apps: Vec::new(),
        }
    }

    #[test]
    fn a_closed_microphone_is_an_error_with_its_reason() {
        let v = Listen::Denied(Some(Blocker::App)).json(Some("aus"));
        assert_eq!(v["state"], "error");
        assert_eq!(v["reason"], "microphone_denied");
        assert_eq!(v["blocker"], "app");
        assert_eq!(v["message"], "aus");
        // Found out only when opening it: no switch to name.
        let v = Listen::Denied(None).json(None);
        assert_eq!(v["reason"], "microphone_denied");
        assert!(v.get("blocker").is_none());
        assert!(Listen::Error.json(None)["reason"].is_null());
        let m = microphone_json(Microphone::Blocked(Blocker::DesktopApps));
        assert_eq!(m, json!({ "access": "blocked", "blocker": "desktop_apps" }));
        assert_eq!(microphone_json(Microphone::Allowed), json!({ "access": "allowed", "blocker": null }));
        let f: source::Failure = emberwick_speech::SpeechError::MicrophoneAccessDenied.into();
        assert!(f.denied && !f.message.is_empty());
        let f: source::Failure = emberwick_speech::SpeechError::NoMicrophone.into();
        assert!(!f.denied);
    }

    #[test]
    fn a_new_phrase_is_compared_with_every_other_one() {
        let jarvis = phrase("j", "Hey Jarvis", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let travis = phrase("t", "Hey Travis", &[0, 1, 2, 3, 4, 5, 6, 7, 30, 31]);
        let other = phrase("o", "Hallo Rechner", &[40, 41, 42, 43, 44, 45, 46, 47, 48, 49]);
        let all = vec![jarvis.clone(), travis.clone(), other.clone()];
        // Recording "Hey Jarvis" anew: like itself, but that one is skipped.
        let new = jarvis.templates();
        let hits = similar_to(&new, &all, Some("j"));
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].0, "t");
        assert!(hits[0].2 >= SIMILAR);
        // A new phrase that sounds like both: the closer one first.
        let hits = similar_to(&new, &all, None);
        assert_eq!(
            hits.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(),
            ["j", "t"]
        );
        // Something else entirely warns about nothing.
        assert!(similar_to(&other.templates(), &[jarvis, travis], None).is_empty());
        assert!(similar_message(&[]).is_none());
    }

    #[test]
    fn the_warning_names_the_similar_phrases_in_both_languages() {
        let hits = vec![("t".to_string(), "Hey Travis".to_string(), 0.7)];
        use emberwick_core::i18n::{Lang, scoped};
        let de = {
            let _de = scoped(Lang::De);
            similar_message(&hits).unwrap()
        };
        assert!(de.contains("„Hey Travis“"), "{de}");
        let _en = scoped(Lang::En);
        let en = similar_message(&hits).unwrap();
        assert!(en.contains("\"Hey Travis\"") && en.contains("trigger"), "{en}");
    }
}
