//! For the runtime manager: the consent requests its dialog shows, one after another.
//!
//! The runtime starts the manager with `--consent <id>`. More requests can come while the
//! dialog is open; the runtime then starts another manager, which hands over to the open
//! dialog, and that one finds them with `runtime.consent.list`. [`ConsentQueue`] keeps
//! them in order, answers them, drops those whose time is up and, when the dialog closes,
//! denies what is still open. The dialog only shows [`ConsentQueue::current`]. Time comes
//! in from outside, so the flow is tested without waiting.

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::protocol::{code, method};
use crate::{Client, Error};

/// A folder for the semantic search.
pub const KIND_INDEX_FOLDER: &str = "index.folder";
/// Being told when the user says one of their wake words.
pub const KIND_WAKEWORD_NOTIFY: &str = "wakeword.notify";
/// Getting the audio of what the user says after a wake word.
pub const KIND_WAKEWORD_AUDIO: &str = "wakeword.audio";
/// What a program may read in a shared folder (`content` of a request).
pub const CONTENT_NOTES: &str = "notes";
pub const CONTENT_PHOTOS: &str = "photos";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentRequest {
    pub id: String,
    pub kind: String,
    /// What the program called itself in `runtime.hello`. May be empty, and proves nothing:
    /// [`ConsentRequest::app_exe`] is what Windows reports.
    pub app_name: String,
    /// Full path of the program's executable, from the pipe.
    pub app_exe: String,
    /// The folder of an `index.folder` request; empty for the other kinds.
    pub folder: String,
    /// What the program wants to read there: `notes` or `photos`.
    pub content: String,
    /// The wake word of a `wakeword.*` request: its id and how the user wrote it.
    pub phrase_id: String,
    pub phrase: String,
    /// When the runtime stops waiting for the answer.
    pub deadline: Instant,
}

impl ConsentRequest {
    /// A request as `runtime.consent.get` and `list` report it; `None` for one that was
    /// answered already or lacks a field.
    pub fn parse(v: &Value, now: Instant) -> Option<ConsentRequest> {
        if v.get("answered").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
        let kind = text(v.get("kind")).unwrap_or_else(|| KIND_INDEX_FOLDER.into());
        let (folder, phrase_id, phrase) = match kind.as_str() {
            KIND_INDEX_FOLDER => (text(v.get("folder"))?, String::new(), String::new()),
            KIND_WAKEWORD_NOTIFY | KIND_WAKEWORD_AUDIO => {
                let p = v.get("phrase")?;
                (String::new(), text(p.get("id"))?, text(p.get("name"))?)
            }
            // A kind this manager does not know: it cannot say what it would allow.
            _ => return None,
        };
        Some(ConsentRequest {
            id: text(v.get("id")).filter(|id| !id.is_empty())?,
            kind,
            app_name: text(v.get("app").and_then(|a| a.get("name"))).unwrap_or_default(),
            app_exe: text(v.get("app").and_then(|a| a.get("exe"))).unwrap_or_default(),
            folder,
            // Runtimes from before photos asked only for notes.
            content: text(v.get("content")).unwrap_or_else(|| CONTENT_NOTES.into()),
            phrase_id,
            phrase,
            deadline: now + Duration::from_millis(v.get("expires_in_ms")?.as_u64()?),
        })
    }

    pub fn is_wakeword(&self) -> bool {
        self.kind == KIND_WAKEWORD_NOTIFY || self.kind == KIND_WAKEWORD_AUDIO
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }
}

/// What the dialog needs from the runtime. [`Client`] is the real one; tests use a fake.
pub trait ConsentApi {
    /// `runtime.consent.list`: the open requests, oldest first.
    fn list(&mut self) -> Result<Vec<Value>, Error>;
    /// `runtime.consent.get`; `Ok(None)` if the request is unknown or over.
    fn get(&mut self, id: &str) -> Result<Option<Value>, Error>;
    /// `runtime.consent.answer`; `Ok(false)` if the request was over already.
    fn answer(&mut self, id: &str, allow: bool) -> Result<bool, Error>;
}

fn not_found(e: &Error) -> bool {
    matches!(e, Error::Rpc { code: c, .. } if *c == code::NOT_FOUND)
}

impl ConsentApi for Client {
    fn list(&mut self) -> Result<Vec<Value>, Error> {
        let r = self.call(method::CONSENT_LIST, json!({}))?;
        Ok(r["requests"].as_array().cloned().unwrap_or_default())
    }

    fn get(&mut self, id: &str) -> Result<Option<Value>, Error> {
        match self.call(method::CONSENT_GET, json!({ "id": id })) {
            Ok(v) => Ok(Some(v)),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn answer(&mut self, id: &str, allow: bool) -> Result<bool, Error> {
        match self.call(method::CONSENT_ANSWER, json!({ "id": id, "allow": allow })) {
            Ok(_) => Ok(true),
            Err(e) if not_found(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// How a request ended for the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allowed,
    Denied,
    /// The dialog was closed while it was open: counts as no.
    Closed,
    /// Its time ran out before the user answered; the runtime answers the program.
    Expired,
    /// Over before the answer arrived: answered elsewhere, or its program hung up.
    Gone,
}

#[derive(Debug, Default)]
pub struct ConsentQueue {
    queue: VecDeque<ConsentRequest>,
    /// Every id ever queued, so one that ended does not come back from a list.
    seen: HashSet<String>,
    decisions: Vec<(String, Decision)>,
}

impl ConsentQueue {
    /// The open requests, `first` (the id from `--consent`) at the front if it is still
    /// open.
    pub fn load(
        api: &mut dyn ConsentApi,
        first: Option<&str>,
        now: Instant,
    ) -> Result<ConsentQueue, Error> {
        let mut q = ConsentQueue::default();
        if let Some(id) = first
            && let Some(r) = api.get(id)?.and_then(|v| ConsentRequest::parse(&v, now))
        {
            q.push(r);
        }
        q.refresh(api, now)?;
        Ok(q)
    }

    fn push(&mut self, r: ConsentRequest) {
        if self.seen.insert(r.id.clone()) {
            self.queue.push_back(r);
        }
    }

    /// Adds requests that came since and drops those the runtime no longer lists (their
    /// program hung up, or they were answered elsewhere). True if the current one changed.
    pub fn refresh(&mut self, api: &mut dyn ConsentApi, now: Instant) -> Result<bool, Error> {
        let before = self.current_id();
        let listed: Vec<ConsentRequest> = api
            .list()?
            .iter()
            .filter_map(|v| ConsentRequest::parse(v, now))
            .collect();
        let gone: Vec<String> = self
            .queue
            .iter()
            .filter(|r| !listed.iter().any(|l| l.id == r.id))
            .map(|r| r.id.clone())
            .collect();
        for id in gone {
            self.queue.retain(|r| r.id != id);
            self.decisions.push((id, Decision::Gone));
        }
        for r in listed {
            self.push(r);
        }
        Ok(self.current_id() != before)
    }

    /// The request to show.
    pub fn current(&self) -> Option<&ConsentRequest> {
        self.queue.front()
    }

    fn current_id(&self) -> Option<String> {
        self.current().map(|r| r.id.clone())
    }

    /// Requests waiting behind the current one.
    pub fn waiting(&self) -> usize {
        self.queue.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Drops requests whose time is up. True if the current one changed.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.current_id();
        let mut kept = VecDeque::with_capacity(self.queue.len());
        for r in self.queue.drain(..) {
            if r.remaining(now).is_zero() {
                self.decisions.push((r.id, Decision::Expired));
            } else {
                kept.push_back(r);
            }
        }
        self.queue = kept;
        self.current_id() != before
    }

    /// Answers the current request and moves on to the next. A request the runtime no
    /// longer knows ends as [`Decision::Gone`]; when the runtime cannot be reached, the
    /// request is dropped as well (it ended with the runtime) and the error returned.
    pub fn answer(&mut self, api: &mut dyn ConsentApi, allow: bool) -> Result<Decision, Error> {
        let Some(r) = self.queue.pop_front() else {
            return Ok(Decision::Gone);
        };
        let result = api.answer(&r.id, allow);
        let decision = match &result {
            Ok(true) if allow => Decision::Allowed,
            Ok(true) => Decision::Denied,
            Ok(false) | Err(_) => Decision::Gone,
        };
        self.decisions.push((r.id, decision));
        result.map(|_| decision)
    }

    /// The dialog closes: every request still open is denied. Returns the errors of
    /// answers that did not reach the runtime.
    pub fn close(&mut self, api: &mut dyn ConsentApi) -> Vec<Error> {
        let mut errors = Vec::new();
        while let Some(r) = self.queue.pop_front() {
            let decision = match api.answer(&r.id, false) {
                Ok(true) => Decision::Closed,
                Ok(false) => Decision::Gone,
                Err(e) => {
                    errors.push(e);
                    Decision::Gone
                }
            };
            self.decisions.push((r.id, decision));
        }
        errors
    }

    /// How each request this dialog had ended, in order.
    pub fn decisions(&self) -> &[(String, Decision)] {
        &self.decisions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A runtime that keeps requests the way `runtime.consent.*` does.
    #[derive(Default)]
    struct FakeRuntime {
        open: Vec<(String, u64)>,
        answers: HashMap<String, bool>,
        down: bool,
    }

    impl FakeRuntime {
        fn ask(&mut self, id: &str, ms: u64) {
            self.open.push((id.to_string(), ms));
        }

        fn entry(&self, id: &str, ms: u64) -> Value {
            json!({
                "id": id, "kind": "index.folder",
                "app": {"name": format!("App {id}"), "exe": format!(r"C:\Programme\{id}.exe")},
                "folder": format!(r"C:\Notizen\{id}"), "expires_in_ms": ms, "answered": false,
            })
        }
    }

    impl ConsentApi for FakeRuntime {
        fn list(&mut self) -> Result<Vec<Value>, Error> {
            if self.down {
                return Err(Error::Protocol("weg".into()));
            }
            Ok(self
                .open
                .iter()
                .map(|(id, ms)| self.entry(id, *ms))
                .collect())
        }

        fn get(&mut self, id: &str) -> Result<Option<Value>, Error> {
            Ok(self
                .open
                .iter()
                .find(|(i, _)| i == id)
                .map(|(i, ms)| self.entry(i, *ms)))
        }

        fn answer(&mut self, id: &str, allow: bool) -> Result<bool, Error> {
            if self.down {
                return Err(Error::Protocol("weg".into()));
            }
            let Some(i) = self.open.iter().position(|(i, _)| i == id) else {
                return Ok(false);
            };
            self.open.remove(i);
            self.answers.insert(id.to_string(), allow);
            Ok(true)
        }
    }

    #[test]
    fn requests_parse_and_skip_answered_ones() {
        let now = Instant::now();
        let rt = FakeRuntime::default();
        let r = ConsentRequest::parse(&rt.entry("a", 90_000), now).unwrap();
        assert_eq!(r.app_name, "App a");
        assert_eq!(r.app_exe, r"C:\Programme\a.exe");
        assert_eq!(r.folder, r"C:\Notizen\a");
        assert_eq!(r.remaining(now), Duration::from_secs(90));
        let mut answered = rt.entry("a", 1000);
        answered["answered"] = json!(true);
        assert!(ConsentRequest::parse(&answered, now).is_none());
        assert!(ConsentRequest::parse(&json!({"id": "x"}), now).is_none());
        assert!(!r.is_wakeword());
    }

    #[test]
    fn wake_word_requests_carry_their_phrase() {
        let now = Instant::now();
        for kind in [KIND_WAKEWORD_NOTIFY, KIND_WAKEWORD_AUDIO] {
            let v = json!({
                "id": "w", "kind": kind, "app": {"name": "Plugin", "exe": r"C:\P\p.exe"},
                "phrase": {"id": "0123456789abcdef", "name": "Hey Pille"},
                "expires_in_ms": 1000, "answered": false,
            });
            let r = ConsentRequest::parse(&v, now).unwrap();
            assert!(r.is_wakeword());
            assert_eq!((r.phrase_id.as_str(), r.phrase.as_str()), ("0123456789abcdef", "Hey Pille"));
            assert_eq!(r.kind, kind);
            assert!(r.folder.is_empty());
            let mut no_phrase = v.clone();
            no_phrase.as_object_mut().unwrap().remove("phrase");
            assert!(ConsentRequest::parse(&no_phrase, now).is_none());
        }
        // Never shown as something it is not.
        let unknown = json!({"id": "u", "kind": "camera.photo", "folder": r"C:\X", "expires_in_ms": 1000});
        assert!(ConsentRequest::parse(&unknown, now).is_none());
    }

    #[test]
    fn allow_and_deny_answer_the_shown_request() {
        let now = Instant::now();
        let mut rt = FakeRuntime::default();
        rt.ask("a", 120_000);
        rt.ask("b", 120_000);
        let mut q = ConsentQueue::load(&mut rt, Some("b"), now).unwrap();
        // The request the dialog was started for comes first.
        assert_eq!(q.current().unwrap().id, "b");
        assert_eq!(q.waiting(), 1);
        assert_eq!(q.answer(&mut rt, true).unwrap(), Decision::Allowed);
        assert_eq!(q.current().unwrap().id, "a");
        assert_eq!(q.answer(&mut rt, false).unwrap(), Decision::Denied);
        assert!(q.is_empty());
        assert_eq!(
            rt.answers,
            HashMap::from([("a".into(), false), ("b".into(), true)])
        );
        assert!(rt.open.is_empty());
    }

    #[test]
    fn closing_denies_everything_still_open() {
        let now = Instant::now();
        let mut rt = FakeRuntime::default();
        for id in ["a", "b", "c"] {
            rt.ask(id, 120_000);
        }
        let mut q = ConsentQueue::load(&mut rt, Some("a"), now).unwrap();
        q.answer(&mut rt, true).unwrap();
        assert!(q.close(&mut rt).is_empty());
        assert!(q.is_empty());
        assert!(!rt.answers["b"] && !rt.answers["c"]);
        assert_eq!(
            q.decisions(),
            [
                ("a".to_string(), Decision::Allowed),
                ("b".to_string(), Decision::Closed),
                ("c".to_string(), Decision::Closed)
            ]
        );
    }

    #[test]
    fn expired_requests_leave_without_an_answer() {
        let now = Instant::now();
        let mut rt = FakeRuntime::default();
        rt.ask("kurz", 1_000);
        rt.ask("lang", 60_000);
        let mut q = ConsentQueue::load(&mut rt, Some("kurz"), now).unwrap();
        assert!(!q.expire(now + Duration::from_millis(999)));
        assert!(q.expire(now + Duration::from_secs(1)));
        assert_eq!(q.current().unwrap().id, "lang");
        assert!(
            rt.answers.is_empty(),
            "the runtime answers expired requests itself"
        );
        // The runtime still lists it a moment longer: it does not come back.
        q.refresh(&mut rt, now + Duration::from_secs(1)).unwrap();
        assert_eq!(q.current().unwrap().id, "lang");
        assert_eq!(q.waiting(), 0);
        assert!(q.expire(now + Duration::from_secs(61)));
        assert!(q.is_empty());
        assert_eq!(q.decisions()[0], ("kurz".to_string(), Decision::Expired));
    }

    #[test]
    fn later_requests_queue_up_and_vanished_ones_go() {
        let now = Instant::now();
        let mut rt = FakeRuntime::default();
        rt.ask("a", 120_000);
        let mut q = ConsentQueue::load(&mut rt, Some("a"), now).unwrap();
        // A second program asks while the dialog is open.
        rt.ask("b", 120_000);
        assert!(!q.refresh(&mut rt, now).unwrap(), "the shown request stays");
        assert_eq!(q.waiting(), 1);
        // The first program hung up: its request is gone, the next one shows.
        rt.open.retain(|(id, _)| id != "a");
        assert!(q.refresh(&mut rt, now).unwrap());
        assert_eq!(q.current().unwrap().id, "b");
        // Answered by someone else meanwhile: the answer finds nothing.
        rt.open.clear();
        assert_eq!(q.answer(&mut rt, true).unwrap(), Decision::Gone);
        assert!(rt.answers.is_empty());
    }

    #[test]
    fn a_request_already_over_starts_an_empty_dialog() {
        let now = Instant::now();
        let mut rt = FakeRuntime::default();
        let q = ConsentQueue::load(&mut rt, Some("alt"), now).unwrap();
        assert!(q.is_empty());
        let q = ConsentQueue::load(&mut rt, None, now).unwrap();
        assert!(q.current().is_none());
    }

    #[test]
    fn a_runtime_that_went_away_ends_the_requests() {
        let now = Instant::now();
        let mut rt = FakeRuntime::default();
        rt.ask("a", 120_000);
        rt.ask("b", 120_000);
        let mut q = ConsentQueue::load(&mut rt, None, now).unwrap();
        rt.down = true;
        assert!(q.answer(&mut rt, true).is_err());
        assert_eq!(q.close(&mut rt).len(), 1);
        assert!(q.is_empty());
        assert!(q.decisions().iter().all(|(_, d)| *d == Decision::Gone));
    }
}
