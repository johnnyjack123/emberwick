//! `tts.*`: reading text aloud for clients, also while the text is still arriving
//! (`tts.append`), or into a WAV file. The local Pocket TTS voices speak where they are
//! installed (each sentence in its language), Windows' voices otherwise.
//!
//! One voice speaks at a time: utterances of all clients queue up in one
//! [`Speaker`]. Each utterance belongs to the connection that started it; only
//! that one hears its notifications and may change or stop it, and it is
//! stopped when that connection closes.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use serde_json::{Map, Value, json};

use emberwick_core::config::Config;
use emberwick_core::i18n::Lang;
use emberwick_core::{info, tr};
use emberwick_runtime_client::protocol::method;
use emberwick_tts::{Event, Prosody, Reason, Request, Speaker, Voice, render};

use super::rpc::{self, Params, RpcError};
use super::server::Conn;
use super::service::Service;
use super::{State, modules};

/// Plays into nothing (tests of the runtime, which must stay silent).
pub const ENV_SINK: &str = "EMBERWICK_TTS_SINK";

pub struct Tts {
    pub service: Service<Arc<Speaker>>,
    /// The loaded speaker, for `tts.append`/`tts.stop` without waiting for the service.
    speaker: Mutex<Weak<Speaker>>,
    /// Who started each live utterance.
    routes: Arc<Mutex<HashMap<u64, Route>>>,
}

struct Route {
    conn: Weak<Conn>,
    conn_id: u32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn name(id: u64) -> String {
    format!("u{id}")
}

impl Tts {
    pub fn new(service: Service<Arc<Speaker>>) -> Self {
        Self {
            service,
            speaker: Mutex::new(Weak::new()),
            routes: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn speaker(&self) -> Option<Arc<Speaker>> {
        lock(&self.speaker).upgrade()
    }

    /// The live utterance `text` names, if this connection owns it.
    fn owned(&self, conn: &Conn, text: &str) -> Result<u64, RpcError> {
        let id = text.strip_prefix('u').and_then(|n| n.parse::<u64>().ok());
        match id {
            Some(id)
                if lock(&self.routes)
                    .get(&id)
                    .is_some_and(|r| r.conn_id == conn.id) =>
            {
                Ok(id)
            }
            _ => Err(RpcError::invalid_input(tr!(
                "„{text}“ ist keine laufende Ausgabe dieser Verbindung.",
                "\"{text}\" isn't a running utterance of this connection.",
                text = text
            ))),
        }
    }

    fn of_connection(&self, conn_id: u32) -> Vec<u64> {
        lock(&self.routes)
            .iter()
            .filter(|(_, r)| r.conn_id == conn_id)
            .map(|(id, _)| *id)
            .collect()
    }

    /// The connection closed: what it started stops.
    pub fn disconnected(&self, conn_id: u32) {
        let ids = self.of_connection(conn_id);
        if let Some(speaker) = self.speaker() {
            for id in &ids {
                speaker.stop(*id, Reason::Stopped);
            }
            // A pause of this client must not hold the next one's speech.
            if lock(&self.routes).values().all(|r| r.conn_id == conn_id) {
                speaker.resume();
            }
        }
    }
}

/// Whether `tts.speak` writes a file (slow, runs on its own thread) instead of playing.
pub fn wants_file(params: &Map<String, Value>) -> bool {
    params.get("output").is_some_and(Value::is_object)
}

fn load(state: &Arc<State>) -> Result<Arc<Speaker>, RpcError> {
    let routes = state.tts.routes.clone();
    let weak = Arc::downgrade(state);
    let events = move |e: Event| on_event(&routes, &weak, e);
    let silent = std::env::var(ENV_SINK).is_ok_and(|v| v == "null");
    let speaker = emberwick_tts::all_voices_speaker(silent, events)
        .map_err(|e| RpcError::unavailable(e.to_string()))?;
    speaker.warm_up();
    let speaker = Arc::new(speaker);
    *lock(&state.tts.speaker) = Arc::downgrade(&speaker);
    Ok(speaker)
}

/// Runs on the speaker's playback thread.
fn on_event(routes: &Mutex<HashMap<u64, Route>>, state: &Weak<State>, e: Event) {
    match e {
        Event::Segment {
            utterance,
            index,
            text,
            lang,
            voice,
            start_ms,
            duration_ms,
        } => {
            let conn = lock(routes).get(&utterance).and_then(|r| r.conn.upgrade());
            if let Some(conn) = conn {
                conn.send(&rpc::notification(
                    method::TTS_SEGMENT,
                    json!({
                        "utterance": name(utterance),
                        "index": index,
                        "text": text,
                        "lang": lang.code(),
                        "voice": voice,
                        "start_ms": start_ms,
                        // null while the voice is still making the piece.
                        "duration_ms": duration_ms,
                    }),
                ));
            }
        }
        Event::Done { utterance, reason } => {
            let conn = {
                let mut routes = lock(routes);
                let route = routes.remove(&utterance);
                if routes.is_empty()
                    && let Some(state) = state.upgrade()
                {
                    state.tts.service.set_busy(false);
                    state.changed();
                }
                route.and_then(|r| r.conn.upgrade())
            };
            if let Some(conn) = conn {
                let mut params = json!({
                    "utterance": name(utterance),
                    "reason": reason.as_str(),
                });
                if let Reason::Error(e) = &reason {
                    params["error"] = json!(e);
                }
                conn.send(&rpc::notification(method::TTS_DONE, params));
            }
        }
    }
}

fn voice_json(v: &emberwick_tts::Voice) -> Value {
    json!({
        "id": v.id,
        "name": v.name,
        "language": v.language,
        "gender": v.gender.as_str(),
        "engine": v.engine,
    })
}

fn engine_error(e: emberwick_tts::TtsError) -> RpcError {
    match e {
        emberwick_tts::TtsError::NoVoice(_) => RpcError::invalid_input(e.to_string()),
        _ => RpcError::unavailable(e.to_string()),
    }
}

/// `tts.voices`
pub fn voices(state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let only = parse_lang(&p)?;
    let cfg = state.reload_config();
    modules::check(state.tts.service.module, &cfg)?;
    let all = emberwick_tts::voices().map_err(engine_error)?;
    // What speaks without `voices`: there is no setting for it, so every program hears
    // the same automatic choice.
    let mut defaults = Map::new();
    for lang in Lang::ALL {
        let default = emberwick_tts::default_voice(lang)
            .map_err(engine_error)?
            .map(|v| v.id);
        defaults.insert(lang.code().into(), json!(default));
    }
    let voices: Vec<Value> = all
        .iter()
        .filter(|v| only.is_none_or(|l| v.lang() == Some(l)))
        .map(voice_json)
        .collect();
    Ok(json!({ "voices": voices, "defaults": defaults }))
}

fn parse_lang(p: &Params) -> Result<Option<Lang>, RpcError> {
    match p.str("lang")? {
        None | Some("auto") => Ok(None),
        Some("de") => Ok(Some(Lang::De)),
        Some("en") => Ok(Some(Lang::En)),
        Some(other) => Err(RpcError::invalid_params(tr!(
            "„lang“ muss „auto“, „de“ oder „en“ sein, nicht „{other}“.",
            "\"lang\" must be \"auto\", \"de\" or \"en\", not \"{other}\".",
            other = other
        ))),
    }
}

struct Speak<'a> {
    text: &'a str,
    last: bool,
    queue: bool,
    req: Request,
    file: Option<std::path::PathBuf>,
}

/// The installed voices, asked only when a request names one.
type Installed<'f> = &'f dyn Fn() -> Result<Vec<Voice>, RpcError>;

fn installed_voices() -> Result<Vec<Voice>, RpcError> {
    emberwick_tts::voices().map_err(engine_error)
}

/// A voice per language from `voices` (`{"de": id, "en": id}`); `None` where the runtime
/// chooses. A voice that is not installed (any more) is left to the automatic choice
/// rather than failing the request: programs keep the user's choice across sessions,
/// and a removed voice package must not silence them. Keys of other languages are
/// ignored, so programs may already send them.
fn parse_voices(p: &Params, installed: Installed) -> Result<Option<[Option<String>; 2]>, RpcError> {
    if !p.has("voices") {
        return Ok(None);
    }
    let v = p.object("voices")?;
    let mut out: [Option<String>; 2] = [None, None];
    let mut all: Option<Vec<Voice>> = None;
    for (slot, lang) in out.iter_mut().zip([Lang::De, Lang::En]) {
        let Some(id) = v.str(lang.code())?.map(str::trim).filter(|id| !id.is_empty()) else {
            continue;
        };
        if all.is_none() {
            all = Some(installed()?);
        }
        let found = all
            .iter()
            .flatten()
            .find(|voice| voice.id.eq_ignore_ascii_case(id));
        match found {
            None => info!("Vorlesen: Stimme {id} nicht installiert, wähle automatisch"),
            Some(voice) if voice.lang() != Some(lang) => {
                return Err(RpcError::invalid_params(tr!(
                    "„voices.{code}“: Die Stimme „{id}“ spricht nicht {lang}.",
                    "\"voices.{code}\": the voice \"{id}\" doesn't speak {lang}.",
                    code = lang.code(),
                    id = id,
                    lang = match lang {
                        Lang::De => tr!("Deutsch", "German"),
                        Lang::En => tr!("Englisch", "English"),
                    }
                )));
            }
            Some(voice) => *slot = Some(voice.id.clone()),
        }
    }
    Ok(Some(out))
}

fn parse_speak<'a>(p: &Params<'a>, cfg: &Config, installed: Installed) -> Result<Speak<'a>, RpcError> {
    let Some(text) = p.str("text")? else {
        return Err(RpcError::invalid_params(tr!(
            "Parameter „text“ fehlt.",
            "Parameter \"text\" is missing."
        )));
    };
    let plain = match p.str("format")? {
        None | Some("markdown") => false,
        Some("text") => true,
        Some(other) => {
            return Err(RpcError::invalid_params(tr!(
                "„format“ muss „markdown“ oder „text“ sein, nicht „{other}“.",
                "\"format\" must be \"markdown\" or \"text\", not \"{other}\".",
                other = other
            )));
        }
    };
    let mut lang = parse_lang(p)?;
    // Without `voices` and `rate` the runtime chooses: the first own voice of each
    // language, else Windows' default, at normal speed. It keeps no setting of its own
    // for that; programs send what their user chose.
    let [voice_de, voice_en] = parse_voices(p, installed)?.unwrap_or_default();
    let mut req = Request {
        lang,
        fallback: Some(emberwick_core::i18n::resolve(cfg.general.language)),
        voice_de,
        voice_en,
        prosody: Prosody {
            rate: p
                .f32("rate", Prosody::MIN_RATE..=Prosody::MAX_RATE)?
                .unwrap_or(1.0),
            volume: p.f32("volume", 0.0..=1.0)?.unwrap_or(1.0),
        },
        plain,
    };
    if let Some(id) = p.str("voice")?.filter(|v| !v.trim().is_empty()) {
        let voices = installed()?;
        let Some(voice) = voices.iter().find(|v| v.id.eq_ignore_ascii_case(id.trim())) else {
            return Err(RpcError::invalid_params(tr!(
                "Die Stimme „{id}“ ist nicht installiert (siehe tts.voices).",
                "The voice \"{id}\" isn't installed (see tts.voices).",
                id = id
            )));
        };
        let Some(voice_lang) = voice.lang() else {
            return Err(RpcError::invalid_params(tr!(
                "Die Stimme „{id}“ spricht weder Deutsch noch Englisch.",
                "The voice \"{id}\" speaks neither German nor English.",
                id = id
            )));
        };
        if lang.is_some_and(|l| l != voice_lang) {
            return Err(RpcError::invalid_params(tr!(
                "Die Stimme „{id}“ passt nicht zu „lang“.",
                "The voice \"{id}\" doesn't match \"lang\".",
                id = id
            )));
        }
        // A chosen voice fixes the language.
        lang = Some(voice_lang);
        req.lang = lang;
        match voice_lang {
            Lang::De => req.voice_de = Some(voice.id.clone()),
            Lang::En => req.voice_en = Some(voice.id.clone()),
        }
    }
    let last = p.bool("final")?.unwrap_or(true);
    let file = match p.str("output") {
        Ok(None) | Ok(Some("play")) => None,
        Ok(Some(other)) => {
            return Err(RpcError::invalid_params(tr!(
                "„output“ muss „play“ oder {{\"path\": …}} sein, nicht „{other}“.",
                "\"output\" must be \"play\" or {{\"path\": …}}, not \"{other}\".",
                other = other
            )));
        }
        // Not a string: an object with the file path.
        Err(_) => {
            let out = p.object("output")?;
            let path = super::absolute_path(out.str("path")?.unwrap_or_default(), "output.path")?;
            let wav = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav"));
            if !wav {
                return Err(RpcError::invalid_params(tr!(
                    "„output.path“ muss auf .wav enden.",
                    "\"output.path\" must end in .wav."
                )));
            }
            if !last {
                return Err(RpcError::invalid_params(tr!(
                    "Eine WAV-Datei braucht den ganzen Text auf einmal („final“: true).",
                    "A WAV file needs the whole text at once (\"final\": true)."
                )));
            }
            Some(path)
        }
    };
    Ok(Speak {
        text,
        last,
        queue: p.bool("queue")?.unwrap_or(false),
        req,
        file,
    })
}

/// `tts.speak`
pub fn speak(
    conn: &Arc<Conn>,
    state: &Arc<State>,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    modules::check(state.tts.service.module, &cfg)?;
    let s = parse_speak(&Params::new(params), &cfg, &installed_voices)?;
    if let Some(path) = &s.file {
        // Through the module like any model request: the file shares the voices the
        // speaker has loaded, and they go after the idle time.
        let run = state
            .tts
            .service
            .run(engine_name(), || load(state), |speaker| Ok(speaker.clone()))?;
        return write_file(&run.value, path, s.text, s.req);
    }
    let run = state
        .tts
        .service
        .run(engine_name(), || load(state), |speaker| Ok(speaker.clone()))?;
    let speaker = run.value;
    if !s.queue {
        for id in state.tts.of_connection(conn.id) {
            speaker.stop(id, Reason::Replaced);
        }
    }
    let id = {
        // Under the lock, so the utterance cannot end before it has its route.
        let mut routes = lock(&state.tts.routes);
        if routes.is_empty() {
            speaker.resume();
        }
        state.tts.service.set_busy(true);
        let id = speaker.speak(s.text, s.last, s.req);
        routes.insert(
            id,
            Route {
                conn: Arc::downgrade(conn),
                conn_id: conn.id,
            },
        );
        id
    };
    state.changed();
    Ok(json!({ "utterance": name(id), "load_ms": run.load_ms }))
}

/// For `runtime.status`: which voices speak.
fn engine_name() -> &'static str {
    if emberwick_tts::pocket::voices(&emberwick_core::paths::models_dir()).is_empty() {
        "onecore"
    } else {
        "pocket+onecore"
    }
}

fn write_file(speaker: &Speaker, path: &Path, text: &str, req: Request) -> Result<Value, RpcError> {
    let text = text.to_string();
    let r = speaker
        .with_engine(move |engine| render::render(engine, &text, &req))
        .and_then(|r| r)
        .map_err(engine_error)?;
    let wav = render::wav_bytes(&r.audio).map_err(|e| RpcError::failed(e.to_string()))?;
    emberwick_core::files::write_user_file(path, &wav).map_err(|e| {
        RpcError::invalid_input(tr!(
            "Die WAV-Datei ließ sich nicht schreiben: {e}",
            "Couldn't write the WAV file: {e}",
            e = e
        ))
    })?;
    info!(
        "Vorlesen in Datei: {} ms Audio, {} Abschnitte",
        r.audio.duration_ms(),
        r.parts.len()
    );
    Ok(json!({
        "path": path.display().to_string(),
        "duration_ms": r.audio.duration_ms(),
        "sample_rate": r.audio.rate,
        "lang": r.lang.code(),
        "voice": r.voice.id,
        "segments": r.parts.iter().map(|p| json!({
            "text": p.text,
            "lang": p.lang.code(),
            "voice": p.voice,
            "start_ms": p.start_ms,
            "duration_ms": p.duration_ms,
        })).collect::<Vec<_>>(),
    }))
}

/// `tts.append`
pub fn append(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let utterance = p.str("utterance")?.unwrap_or_default();
    let id = state.tts.owned(conn, utterance)?;
    let text = p.str("text")?.unwrap_or_default();
    let last = p.bool("final")?.unwrap_or(false);
    let voices = parse_voices(&p, &installed_voices)?;
    let appended = state.tts.speaker().is_some_and(|s| {
        // New voices apply to what is not spoken yet, so they go first.
        let voiced = voices.is_none_or(|[de, en]| s.set_voices(id, de, en));
        voiced && s.append(id, text, last)
    });
    if !appended {
        return Err(RpcError::invalid_input(tr!(
            "„{utterance}“ ist schon zu Ende oder wird gestoppt.",
            "\"{utterance}\" has already ended or is stopping.",
            utterance = utterance
        )));
    }
    Ok(json!({ "utterance": utterance }))
}

/// `tts.stop`: one utterance, or all of this connection.
pub fn stop(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let ids = match p.str("utterance")? {
        Some(u) => vec![state.tts.owned(conn, u)?],
        None => state.tts.of_connection(conn.id),
    };
    let stopped = match state.tts.speaker() {
        Some(s) => ids
            .iter()
            .filter(|&&id| s.stop(id, Reason::Stopped))
            .count(),
        None => 0,
    };
    Ok(json!({ "stopped": stopped }))
}

/// `tts.pause` / `tts.resume`: the voice as a whole, for a connection that has
/// something to say.
pub fn pause(conn: &Conn, state: &State, paused: bool) -> Result<Value, RpcError> {
    let speaker = state
        .tts
        .speaker()
        .filter(|_| !state.tts.of_connection(conn.id).is_empty());
    let Some(speaker) = speaker else {
        return Err(RpcError::invalid_input(tr!(
            "Diese Verbindung liest gerade nichts vor.",
            "This connection isn't reading anything aloud."
        )));
    };
    if paused {
        speaker.pause();
    } else {
        speaker.resume();
    }
    Ok(json!({ "paused": paused }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(id: &str, language: &str, name: &str) -> Voice {
        Voice {
            id: id.into(),
            engine: if id.starts_with("pocket:") { "pocket" } else { "onecore" },
            language: language.into(),
            name: name.into(),
            gender: emberwick_tts::Gender::Unknown,
        }
    }

    /// The voices of a machine with both local packages, independent of this one.
    fn installed() -> Result<Vec<Voice>, RpcError> {
        Ok(vec![
            voice("pocket:de-DE:george", "de-DE", "George"),
            voice("pocket:de-DE:vera", "de-DE", "Vera"),
            voice("pocket:en-US:george", "en-US", "George"),
            voice("onecore:de-DE:Katja", "de-DE", "Katja"),
            voice("onecore:en-US:Zira", "en-US", "Zira"),
        ])
    }

    fn speak_params(v: Value) -> Result<Speak<'static>, RpcError> {
        let map: &'static Map<String, Value> = Box::leak(Box::new(v.as_object().unwrap().clone()));
        parse_speak(&Params::new(map), &Config::default(), &installed)
    }

    fn voices_of<'a>(s: &'a Speak<'_>) -> (Option<&'a str>, Option<&'a str>) {
        (s.req.voice_de.as_deref(), s.req.voice_en.as_deref())
    }

    #[test]
    fn without_voices_the_runtime_chooses() {
        // Older clients send neither `voices` nor `rate`.
        let s = speak_params(json!({ "text": "Hallo" })).unwrap();
        assert_eq!(voices_of(&s), (None, None));
        assert_eq!((s.req.lang, s.req.prosody.rate), (None, 1.0));
        let s = speak_params(json!({ "text": "Hallo", "voices": {} })).unwrap();
        assert_eq!(voices_of(&s), (None, None));
        let s = speak_params(json!({ "text": "Hallo", "voices": { "de": null, "en": " " } })).unwrap();
        assert_eq!(voices_of(&s), (None, None));
    }

    #[test]
    fn voices_name_one_voice_per_language() {
        let s = speak_params(json!({
            "text": "Hallo",
            "voices": { "de": "pocket:de-DE:vera", "en": "ONECORE:en-US:zira" },
            "rate": 1.25,
        }))
        .unwrap();
        // The installed spelling, whatever case the client used.
        assert_eq!(voices_of(&s), (Some("pocket:de-DE:vera"), Some("onecore:en-US:Zira")));
        assert_eq!(s.req.prosody.rate, 1.25);
        let s = speak_params(json!({ "text": "Hi", "voices": { "en": "pocket:en-US:george", "fr": "x" } })).unwrap();
        assert_eq!(voices_of(&s), (None, Some("pocket:en-US:george")));
    }

    #[test]
    fn mixed_languages_keep_detecting_sentence_by_sentence() {
        let s = speak_params(json!({
            "text": "Morgen wird es warm. The forecast says 25 degrees.",
            "voices": { "de": "pocket:de-DE:vera", "en": "onecore:en-US:Zira" },
        }))
        .unwrap();
        // No fixed language: each sentence picks the voice of its own.
        assert_eq!(s.req.lang, None);
        assert_eq!(voices_of(&s), (Some("pocket:de-DE:vera"), Some("onecore:en-US:Zira")));
        // `voice` still fixes the language and wins for it.
        let s = speak_params(json!({
            "text": "Hallo",
            "voice": "onecore:de-DE:Katja",
            "voices": { "de": "pocket:de-DE:vera", "en": "onecore:en-US:Zira" },
        }))
        .unwrap();
        assert_eq!(s.req.lang, Some(Lang::De));
        assert_eq!(voices_of(&s), (Some("onecore:de-DE:Katja"), Some("onecore:en-US:Zira")));
    }

    #[test]
    fn an_unknown_voice_falls_back_but_a_wrong_one_fails() {
        // Not installed (any more): the automatic voice speaks.
        let s = speak_params(json!({
            "text": "Hallo",
            "voices": { "de": "pocket:de-DE:niemand", "en": "onecore:en-US:Zira" },
        }))
        .unwrap();
        assert_eq!(voices_of(&s), (None, Some("onecore:en-US:Zira")));
        for bad in [
            json!({ "text": "x", "voices": { "de": "onecore:en-US:Zira" } }),
            json!({ "text": "x", "voices": "pocket:de-DE:vera" }),
            json!({ "text": "x", "voices": { "de": 3 } }),
        ] {
            let e = speak_params(bad.clone()).err().unwrap_or_else(|| panic!("{bad}"));
            assert_eq!(e.code, emberwick_runtime_client::protocol::code::INVALID_PARAMS, "{bad}");
        }
        // The voices are only listed when a request names one.
        let map = json!({ "text": "x" }).as_object().unwrap().clone();
        let never = || -> Result<Vec<Voice>, RpcError> { panic!("listed voices") };
        assert!(parse_speak(&Params::new(&map), &Config::default(), &never).is_ok());
    }

    #[test]
    fn speak_parameters_are_checked() {
        let s = speak_params(json!({ "text": "Hallo", "rate": 1.5, "final": false })).unwrap();
        assert_eq!((s.text, s.last, s.queue), ("Hallo", false, false));
        assert_eq!(s.req.prosody.rate, 1.5);
        assert!(s.file.is_none());
        let s = speak_params(json!({ "text": "x", "format": "text", "lang": "en" })).unwrap();
        assert!(s.req.plain);
        assert_eq!(s.req.lang, Some(Lang::En));

        for bad in [
            json!({}),
            json!({ "text": "x", "lang": "fr" }),
            json!({ "text": "x", "format": "ssml" }),
            json!({ "text": "x", "rate": 9 }),
            json!({ "text": "x", "output": "speaker" }),
            json!({ "text": "x", "output": { "path": "relativ.wav" } }),
            json!({ "text": "x", "output": { "path": "C:\\x\\a.mp3" } }),
            json!({ "text": "x", "final": false, "output": { "path": "C:\\x\\a.wav" } }),
            json!({ "text": "x", "voice": "onecore:xx-XX:Niemand" }),
        ] {
            assert!(speak_params(bad.clone()).is_err(), "{bad}");
        }
        let s = speak_params(json!({ "text": "x", "output": { "path": "C:\\x\\a.wav" } })).unwrap();
        assert_eq!(s.file.unwrap(), Path::new("C:\\x\\a.wav"));
        assert!(wants_file(
            &json!({ "output": { "path": "C:\\x\\a.wav" } })
                .as_object()
                .unwrap()
                .clone()
        ));
        assert!(!wants_file(
            &json!({ "output": "play" }).as_object().unwrap().clone()
        ));
    }
}
