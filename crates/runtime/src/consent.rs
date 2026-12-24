//! Asking the user before a program gets something it has no approval for: a folder
//! for the semantic search, or one of the user's wake words (being told when it is
//! said, and separately the audio of what is said after it).
//!
//! The runtime has no UI. It starts the runtime manager (a separate app) with
//! `--consent <id>`; the manager reads the request with `runtime.consent.get` and
//! answers with `runtime.consent.answer`. Only a client whose executable is the
//! installed manager may do either. The request that asked waits until the answer
//! comes, the time runs out or its client hangs up.
//!
//! This protects folders and the microphone from programs that ask for more than they
//! should, not from malware running as the same user: that could read the files or
//! open the microphone directly anyway.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use emberwick_core::{app, files, info, tr, warn};
use emberwick_runtime_client::protocol::code;

use crate::index::registry::{self, App, Content};
use crate::rpc::RpcError;
use crate::server::Conn;
use crate::wakeword::Grant;

/// How long a request waits for the user.
pub const TIMEOUT: Duration = Duration::from_secs(120);
/// Tests shorten the wait.
pub const ENV_TIMEOUT_MS: &str = "EMBERWICK_CONSENT_TIMEOUT_MS";
/// The manager's executable instead of the registry value (development, tests).
pub const ENV_MANAGER: &str = "EMBERWICK_RUNTIME_MANAGER";
/// `1`: approve every request without asking. For development and tests; nothing
/// sets it, and every use is logged and marked on the approval.
pub const ENV_DEV_AUTO_APPROVE: &str = "EMBERWICK_DEV_AUTO_APPROVE";
/// Requests waiting at the same time; more are refused as busy.
const MAX_PENDING: usize = 8;

/// The consent variables above only count while the approvals live in a data folder of
/// their own (`EMBERWICK_DATA_DIR`, tests and development). A program that starts its
/// own copy of the runtime with them reaches a folder of its own then, never the user's
/// approvals. The installed runtime does not see them at all (`crate::run`).
fn env_consent(name: &str) -> Option<String> {
    gated(name, std::env::var(name).ok(), emberwick_core::paths::data_dir_redirected)
}

/// `value` of the consent variable `name`, if the data folder is `redirected`.
fn gated(name: &str, value: Option<String>, redirected: impl FnOnce() -> bool) -> Option<String> {
    let value = value.filter(|v| !v.trim().is_empty())?;
    if redirected() {
        return Some(value);
    }
    warn!(
        "{name} gilt nur zusammen mit {}: ignoriert",
        emberwick_core::paths::ENV_DATA_DIR
    );
    None
}

pub fn timeout() -> Duration {
    env_consent(ENV_TIMEOUT_MS)
        .and_then(|v| v.trim().parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(TIMEOUT)
}

pub fn dev_auto_approve() -> bool {
    env_consent(ENV_DEV_AUTO_APPROVE).is_some_and(|v| v.trim() == "1")
}

/// The installed runtime manager: `EMBERWICK_RUNTIME_MANAGER` (see [`env_consent`]),
/// else the registry value `HKCU\Software\Emberwick\Runtime\Manager` the setup writes.
pub fn manager_exe() -> Option<PathBuf> {
    if let Some(p) = env_consent(ENV_MANAGER) {
        return Some(PathBuf::from(p));
    }
    emberwick_runtime_client::registered_path(app::RUNTIME_REG_MANAGER)
}

/// Whether a client running `exe` is the runtime manager.
pub fn is_manager(exe: &str) -> bool {
    !exe.is_empty() && manager_exe().is_some_and(|m| registry::same_path(exe, &m.to_string_lossy()))
}

/// The runtime manager itself: its executable, introduced by its own name. The user's own
/// window onto the runtime, so it needs no consent to the user's wake words and may change
/// every one of them.
pub fn is_manager_app(conn: &Conn) -> bool {
    conn.app().name == app::RUNTIME_MANAGER_CLIENT_NAME && is_manager(&conn.exe)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Allowed,
    Denied,
    Timeout,
    /// No manager is installed, or it could not be started.
    Unavailable,
    /// The client that asked went away.
    Cancelled,
    Busy,
}

/// What a program asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Subject {
    /// Read `content` in a folder for the semantic search.
    Folder { path: PathBuf, content: Content },
    /// One of the user's wake words: be told when it is said, or get what is said after it.
    WakeWord { id: String, phrase: String, grant: Grant },
}

impl Subject {
    fn same(&self, other: &Subject) -> bool {
        match (self, other) {
            (Subject::Folder { path: a, content: x }, Subject::Folder { path: b, content: y }) => {
                x == y && registry::same_path(&a.to_string_lossy(), &b.to_string_lossy())
            }
            (
                Subject::WakeWord { id: a, grant: x, .. },
                Subject::WakeWord { id: b, grant: y, .. },
            ) => a == b && x == y,
            _ => false,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Subject::Folder { .. } => "index.folder",
            Subject::WakeWord { grant: Grant::Notify, .. } => "wakeword.notify",
            Subject::WakeWord { grant: Grant::Audio, .. } => "wakeword.audio",
        }
    }

    /// For the log.
    fn describe(&self) -> String {
        match self {
            Subject::Folder { path, content } => {
                format!("möchte {} durchsuchen ({})", path.display(), content.as_str())
            }
            Subject::WakeWord { phrase, grant: Grant::Notify, .. } => {
                format!("möchte erfahren, wann „{phrase}“ gesagt wird")
            }
            Subject::WakeWord { phrase, grant: Grant::Audio, .. } => {
                format!("möchte hören, was nach „{phrase}“ gesagt wird")
            }
        }
    }

    fn json(&self, v: &mut Value) {
        match self {
            Subject::Folder { path, content } => {
                v["folder"] = json!(path.display().to_string());
                v["content"] = json!(content.as_str());
            }
            Subject::WakeWord { id, phrase, .. } => {
                v["phrase"] = json!({ "id": id, "name": phrase });
            }
        }
    }
}

struct Pending {
    app: App,
    subject: Subject,
    deadline: Instant,
    answer: Option<bool>,
    /// Requests waiting for this answer (the same question asked twice).
    waiters: usize,
}

#[derive(Default)]
pub struct Consents {
    pending: Mutex<HashMap<String, Pending>>,
    answered: Condvar,
}

/// A request id. Only the manager can use one, so it needs to be unique, not secret.
fn new_id() -> String {
    use sha2::Digest;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let seed = format!(
        "{n}:{}:{}:{:?}",
        std::process::id(),
        emberwick_core::time::now_ms(),
        Instant::now()
    );
    sha2::Sha256::digest(seed.as_bytes())[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Consents {
    /// Asks whether `app` may have `subject`. `launch` starts the manager for the
    /// request id; `still_wanted` is false once the asking client hung up.
    pub fn ask(
        &self,
        app: &App,
        subject: &Subject,
        wait: Duration,
        launch: impl FnOnce(&str) -> Result<(), String>,
        still_wanted: impl Fn() -> bool,
    ) -> Outcome {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        // The same question already open: wait for that answer instead of asking twice.
        let existing = pending
            .iter()
            .find(|(_, p)| p.app.same(app) && p.subject.same(subject))
            .map(|(id, _)| id.clone());
        let id = match existing {
            Some(id) => {
                if let Some(p) = pending.get_mut(&id) {
                    p.waiters += 1;
                }
                id
            }
            None => {
                if pending.len() >= MAX_PENDING {
                    return Outcome::Busy;
                }
                let id = new_id();
                pending.insert(
                    id.clone(),
                    Pending {
                        app: app.clone(),
                        subject: subject.clone(),
                        deadline: Instant::now() + wait,
                        answer: None,
                        waiters: 1,
                    },
                );
                drop(pending);
                if let Err(e) = launch(&id) {
                    warn!("Laufzeit-Verwaltung nicht startbar: {e}");
                    self.remove(&id);
                    return Outcome::Unavailable;
                }
                info!(
                    "Zustimmung {id} angefragt: „{}“ ({}) {}",
                    app.name,
                    app.exe,
                    subject.describe()
                );
                pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                id
            }
        };
        loop {
            let Some(p) = pending.get_mut(&id) else {
                return Outcome::Cancelled;
            };
            let now = Instant::now();
            let outcome = match p.answer {
                Some(true) => Some(Outcome::Allowed),
                Some(false) => Some(Outcome::Denied),
                None if now >= p.deadline => Some(Outcome::Timeout),
                None if !still_wanted() => Some(Outcome::Cancelled),
                None => None,
            };
            if let Some(outcome) = outcome {
                // The last one waiting for this answer takes the request away.
                p.waiters -= 1;
                if p.waiters == 0 {
                    pending.remove(&id);
                    if outcome == Outcome::Timeout {
                        info!("Zustimmung {id}: keine Antwort");
                    }
                }
                return outcome;
            }
            // Short slices, so a client that hung up is noticed.
            let slice = (p.deadline - now).min(Duration::from_millis(250));
            pending = self
                .answered
                .wait_timeout(pending, slice)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn remove(&self, id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
    }

    /// The open requests, oldest first, for a manager that is already running.
    pub fn list(&self) -> Vec<Value> {
        let ids: Vec<(Instant, String)> = {
            let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            pending.iter().map(|(id, p)| (p.deadline, id.clone())).collect()
        };
        let mut ids = ids;
        ids.sort();
        ids.into_iter().filter_map(|(_, id)| self.get(&id)).collect()
    }

    /// The request as the manager shows it; `None` if unknown or already over.
    pub fn get(&self, id: &str) -> Option<Value> {
        let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let p = pending.get(id)?;
        let mut v = json!({
            "id": id,
            "kind": p.subject.kind(),
            "app": p.app.to_json(),
            "expires_in_ms": p.deadline.saturating_duration_since(Instant::now()).as_millis() as u64,
            "answered": p.answer.is_some(),
        });
        p.subject.json(&mut v);
        Some(v)
    }

    /// Records the answer; false if the request is unknown or over.
    pub fn answer(&self, id: &str, allow: bool) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(p) = pending.get_mut(id) else {
            return false;
        };
        if p.answer.is_none() {
            p.answer = Some(allow);
            info!("Zustimmung {id}: {}", if allow { "erlaubt" } else { "abgelehnt" });
        }
        self.answered.notify_all();
        true
    }

    pub fn open(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Starts the manager's consent dialog for request `id`.
pub fn launch_manager(id: &str) -> Result<(), String> {
    let exe = manager_exe().ok_or("keine Laufzeit-Verwaltung installiert")?;
    if files::probe(&exe) != Some(files::Kind::File) {
        return Err(format!("{} fehlt", exe.display()));
    }
    let args = format!("{} {id}", app::ARG_CONSENT);
    let pid = emberwick_runtime_client::spawn_program(&exe, &args, Default::default())
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    // The asking client may have handed the foreground to the runtime (the Rust client
    // does); pass it on, so the dialog opens in front instead of only flashing.
    // SAFETY: plain call with a process id; fails harmlessly without the right.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid) };
    Ok(())
}

/// Methods only the runtime manager may call.
pub fn require_manager(conn: &Conn) -> Result<(), RpcError> {
    if is_manager(&conn.exe) {
        return Ok(());
    }
    warn!("{} ist nicht die Laufzeit-Verwaltung: Anfrage abgelehnt", conn.exe);
    Err(RpcError::new(
        code::NOT_MANAGER,
        tr!(
            "Nur die {name}-Verwaltung darf das.",
            "Only the {name} manager may do this.",
            name = app::RUNTIME_DISPLAY_NAME
        ),
    ))
}

/// Asks the user whether the program behind `conn` may have `subject`, unless
/// [`ENV_DEV_AUTO_APPROVE`] says yes for development. `Ok` carries how it was approved
/// (`via` of the approval); a refusal comes as the error to send back.
pub fn ask_user(consents: &Consents, conn: &Conn, subject: &Subject) -> Result<&'static str, RpcError> {
    let app = conn.app();
    if dev_auto_approve() {
        warn!(
            "{ENV_DEV_AUTO_APPROVE} ist gesetzt: „{}“ ({}) {}, ohne Rückfrage erlaubt",
            app.name,
            app.exe,
            subject.describe()
        );
        return Ok(registry::VIA_DEV);
    }
    let outcome = consents.ask(&app, subject, timeout(), launch_manager, || conn.is_open());
    if outcome == Outcome::Allowed {
        return Ok(registry::VIA_CONSENT);
    }
    Err(refusal(outcome, subject))
}

/// The error a program gets when it did not get `subject`.
pub fn refusal(outcome: Outcome, subject: &Subject) -> RpcError {
    let what = match subject {
        Subject::Folder { path, .. } => path.display().to_string(),
        Subject::WakeWord { phrase, .. } => format!("„{phrase}“"),
    };
    let wake = matches!(subject, Subject::WakeWord { .. });
    match outcome {
        Outcome::Allowed => RpcError::failed("allowed"),
        Outcome::Denied => RpcError::new(
            code::CONSENT_DENIED,
            match subject {
                Subject::Folder { .. } => tr!(
                    "Der Zugriff auf {what} wurde nicht erlaubt.",
                    "Access to {what} was not allowed.",
                    what = what
                ),
                Subject::WakeWord { grant: Grant::Notify, .. } => tr!(
                    "Das Weckwort {what} wurde nicht freigegeben.",
                    "The wake word {what} was not shared.",
                    what = what
                ),
                Subject::WakeWord { grant: Grant::Audio, .. } => tr!(
                    "Was nach {what} gesagt wird, wurde nicht freigegeben.",
                    "What is said after {what} was not shared.",
                    what = what
                ),
            },
        ),
        Outcome::Timeout | Outcome::Cancelled => RpcError::new(
            code::CONSENT_TIMEOUT,
            tr!(
                "Keine Antwort auf die Freigabe von {what}.",
                "No answer to the request for {what}.",
                what = what
            ),
        ),
        Outcome::Unavailable => RpcError::new(
            code::CONSENT_UNAVAILABLE,
            if wake {
                tr!(
                    "Weckwörter freizugeben braucht die {name}-Verwaltung; sie ist nicht installiert.",
                    "Sharing wake words needs the {name} manager, which isn't installed.",
                    name = app::RUNTIME_DISPLAY_NAME
                )
            } else {
                tr!(
                    "Freigaben brauchen die {name}-Verwaltung; sie ist nicht installiert.",
                    "Sharing folders needs the {name} manager, which isn't installed.",
                    name = app::RUNTIME_DISPLAY_NAME
                )
            },
        ),
        Outcome::Busy => RpcError::new(
            code::BUSY,
            tr!(
                "Zu viele offene Freigabe-Anfragen.",
                "Too many open sharing requests."
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn app() -> App {
        App {
            name: "Plugin".into(),
            exe: r"C:\Programme\Obsidian\Obsidian.exe".into(),
        }
    }

    fn folder(path: &str, content: Content) -> Subject {
        Subject::Folder {
            path: Path::new(path).to_path_buf(),
            content,
        }
    }

    fn wake(grant: Grant) -> Subject {
        Subject::WakeWord {
            id: "0123456789abcdef".into(),
            phrase: "Hey Pille".into(),
            grant,
        }
    }

    #[test]
    fn wake_word_requests_say_which_phrase_and_what_for() {
        let c = Arc::new(Consents::default());
        for (grant, kind) in [(Grant::Notify, "wakeword.notify"), (Grant::Audio, "wakeword.audio")] {
            let (tx, rx) = std::sync::mpsc::channel::<String>();
            let asker = {
                let c = c.clone();
                std::thread::spawn(move || {
                    c.ask(&app(), &wake(grant), Duration::from_secs(10), |id| {
                        tx.send(id.to_string()).unwrap();
                        Ok(())
                    }, || true)
                })
            };
            let id = rx.recv().unwrap();
            let shown = c.get(&id).unwrap();
            assert_eq!(shown["kind"], kind);
            assert_eq!(shown["phrase"]["id"], "0123456789abcdef");
            assert_eq!(shown["phrase"]["name"], "Hey Pille");
            assert!(shown.get("folder").is_none());
            c.answer(&id, false);
            assert_eq!(asker.join().unwrap(), Outcome::Denied);
        }
        // Being told and hearing the audio are two questions, never one answer.
        assert!(!wake(Grant::Notify).same(&wake(Grant::Audio)));
        assert!(wake(Grant::Audio).same(&wake(Grant::Audio)));
        assert!(!wake(Grant::Notify).same(&folder(r"C:\N", Content::Notes)));
        assert_eq!(
            refusal(Outcome::Denied, &wake(Grant::Audio)).code,
            code::CONSENT_DENIED
        );
        assert_eq!(
            refusal(Outcome::Cancelled, &wake(Grant::Notify)).code,
            code::CONSENT_TIMEOUT
        );
    }

    #[test]
    fn consent_variables_need_a_data_folder_of_their_own() {
        let set = || Some("1".to_string());
        assert_eq!(gated(ENV_DEV_AUTO_APPROVE, set(), || true).as_deref(), Some("1"));
        // With the user's own data (a copy of the runtime started by some program): ignored.
        assert_eq!(gated(ENV_DEV_AUTO_APPROVE, set(), || false), None);
        assert_eq!(gated(ENV_MANAGER, Some(r"C:\x\m.exe".into()), || false), None);
        assert_eq!(gated(ENV_TIMEOUT_MS, Some(" ".into()), || true), None);
        assert_eq!(gated(ENV_TIMEOUT_MS, None, || panic!("not asked without a value")), None);
    }

    #[test]
    fn the_answer_reaches_the_waiting_request() {
        let c = Arc::new(Consents::default());
        for allow in [true, false] {
            let (tx, rx) = std::sync::mpsc::channel::<String>();
            let asker = {
                let c = c.clone();
                std::thread::spawn(move || {
                    c.ask(
                        &app(),
                        &folder(r"C:\Notizen", Content::Notes),
                        Duration::from_secs(10),
                        |id| {
                            tx.send(id.to_string()).unwrap();
                            Ok(())
                        },
                        || true,
                    )
                })
            };
            let id = rx.recv().unwrap();
            let shown = c.get(&id).unwrap();
            assert_eq!(shown["app"]["name"], "Plugin");
            assert_eq!(shown["folder"], r"C:\Notizen");
            assert_eq!(shown["content"], "notes");
            assert_eq!(id.len(), 32);
            assert!(c.answer(&id, allow));
            let want = if allow { Outcome::Allowed } else { Outcome::Denied };
            assert_eq!(asker.join().unwrap(), want);
            assert!(c.get(&id).is_none(), "over once answered");
            assert!(!c.answer(&id, true));
        }
    }

    #[test]
    fn requests_time_out_and_end_with_their_client() {
        let c = Consents::default();
        let started = Instant::now();
        let out = c.ask(&app(), &folder(r"C:\N", Content::Photos), Duration::from_millis(300), |_| Ok(()), || true);
        assert_eq!(out, Outcome::Timeout);
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(c.open(), 0);

        let gone = AtomicBool::new(false);
        let out = c.ask(&app(), &folder(r"C:\N", Content::Photos), Duration::from_secs(30), |_| {
            gone.store(true, Ordering::SeqCst);
            Ok(())
        }, || !gone.load(Ordering::SeqCst));
        assert_eq!(out, Outcome::Cancelled);
        assert_eq!(c.open(), 0);

        let out = c.ask(&app(), &folder(r"C:\N", Content::Photos), Duration::from_secs(30), |_| Err("fehlt".into()), || true);
        assert_eq!(out, Outcome::Unavailable);
        assert_eq!(c.open(), 0);
    }

    #[test]
    fn the_same_question_twice_gets_one_answer() {
        let c = Arc::new(Consents::default());
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let askers: Vec<_> = (0..2)
            .map(|_| {
                let (c, tx) = (c.clone(), tx.clone());
                std::thread::spawn(move || {
                    c.ask(&app(), &folder(r"C:\N", Content::Photos), Duration::from_secs(10), |id| {
                        tx.send(id.to_string()).unwrap();
                        Ok(())
                    }, || true)
                })
            })
            .collect();
        let id = rx.recv().unwrap();
        while c.get(&id).is_some_and(|_| c.pending.lock().unwrap()[&id].waiters < 2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(rx.try_recv().is_err(), "the manager is started once");
        assert!(c.answer(&id, true));
        for a in askers {
            assert_eq!(a.join().unwrap(), Outcome::Allowed);
        }
        assert_eq!(c.open(), 0);
        assert!(!is_manager(""));
    }
}
