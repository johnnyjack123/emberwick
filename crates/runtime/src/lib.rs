//! The local AI runtime: OCR, speech recognition, embeddings, semantic search and
//! speech output for other programs, over JSON-RPC on a named pipe
//! (`docs/runtime-api.md`). A product of its own: it does not need the apps or
//! their resident process.
//!
//! - Clients start it on demand (`emberwick_runtime_client`) and it exits when it has
//!   neither clients nor loaded models, so an idle installation costs no memory.
//! - [`run`] owns the pipe while it runs: the main thread accepts connections, a
//!   thread per connection reads requests, and model work runs on a thread per
//!   request. Each module (OCR, speech recognition; manifests in
//!   `emberwick_models::modules`) loads its model on first use and drops it after its
//!   idle period ([`service`]).
//! - One instance per pipe name, guarded by a mutex. To exit, the runtime first
//!   stops accepting (the pipe name disappears, [`pipe::stop`]), then releases the
//!   mutex: a client that comes in between starts the next instance, which waits for
//!   the mutex.
//! - The `index` module keeps search indexes of folders the user approved for a
//!   program ([`index`], approvals in [`consent`]); a scheduled task wakes the runtime
//!   to sync them, and it exits again when done.
//! - [`cli`] is `--rpc`, a command-line client for tests and scripts, and
//!   `--index-sync`, what the scheduled task runs.

pub mod cli;
mod consent;
mod embed;
mod handle;
mod image;
mod index;
mod llm;
mod memory;
mod modules;
mod ocr;
mod photos;
mod pipe;
mod power;
mod rpc;
mod server;
mod service;
mod stt;
mod tts;
mod usage;
mod vector;
mod wakeword;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    HANDLE, WAIT_ABANDONED, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, INFINITE, ReleaseMutex, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows::core::HSTRING;

use emberwick_core::config::Config;
use emberwick_core::{app, error, info, warn};
use emberwick_models::modules::Module;
use emberwick_ocr::PaddleOcr;

use handle::OwnedHandle;
use pipe::Listener;
use rpc::RpcError;
use service::Service;

/// How long the runtime stays without clients and loaded models before it exits.
const EXIT_GRACE: Duration = Duration::from_secs(10);
/// Tests shorten the grace period to see the runtime come and go.
const ENV_GRACE_MS: &str = "EMBERWICK_RUNTIME_GRACE_MS";
/// Reading a connection needs little stack; model work runs on its own threads.
const CONNECTION_STACK: usize = 256 * 1024;

/// Shared by all connections of the runtime process.
pub struct State {
    pub started: Instant,
    config: Mutex<Config>,
    pub ocr: Service<PaddleOcr>,
    pub stt: Service<stt::Models>,
    pub embed: Service<embed::Embedder>,
    pub index: index::Index,
    /// Open questions to the user, for folders and wake words.
    pub consents: consent::Consents,
    pub tts: tts::Tts,
    pub wakeword: wakeword::WakeWord,
    pub photos: photos::Photos,
    /// Which programs called which modules, for `runtime.status`.
    pub usage: usage::Usage,
    clients: AtomicUsize,
    /// Open connections, for notifications that are not replies (`index.progress`).
    connections: Mutex<Vec<Weak<server::Conn>>>,
    next_connection: AtomicU32,
    /// Wakes the main loop when a deadline may have moved.
    changed: OwnedHandle,
}

fn module(id: &str) -> &'static Module {
    Module::by_id(id).expect("module in the catalog")
}

/// How long a module keeps its model; at once if it was switched off.
fn idle_unload(service_module: &Module, cfg: &Config) -> Duration {
    if service_module.enabled(cfg) {
        service_module.idle_unload(cfg)
    } else {
        Duration::ZERO
    }
}

impl State {
    fn new(config: Config) -> windows::core::Result<Self> {
        // SAFETY: anonymous auto-reset event.
        let changed = OwnedHandle(unsafe { CreateEventW(None, false, false, None)? });
        let (ocr, stt, embed) = (module("ocr"), module("stt"), module("embed"));
        let (index, speech_out, wake, photo) =
            (module("index"), module("tts"), module("wakeword"), module("photos"));
        Ok(Self {
            started: Instant::now(),
            ocr: Service::new(ocr, idle_unload(ocr, &config)),
            stt: Service::new(stt, idle_unload(stt, &config)),
            embed: Service::new(embed, idle_unload(embed, &config)),
            index: index::Index::new(
                index,
                idle_unload(index, &config),
                power::from_env(),
                index::task_from_env(),
            ),
            consents: consent::Consents::default(),
            tts: tts::Tts::new(Service::new(speech_out, idle_unload(speech_out, &config))),
            wakeword: wakeword::WakeWord::new(
                Service::new(wake, idle_unload(wake, &config)),
                &emberwick_core::paths::data_dir().join(emberwick_core::paths::MODULES),
                wakeword::source::from_env(),
                wakeword::source::is_microphone(),
            ),
            photos: photos::Photos::new(photo, idle_unload(photo, &config)),
            config: Mutex::new(config),
            usage: usage::Usage::default(),
            clients: AtomicUsize::new(0),
            connections: Mutex::new(Vec::new()),
            next_connection: AtomicU32::new(1),
            changed,
        })
    }

    pub fn config(&self) -> Config {
        self.config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Re-reads the settings, so engine choice, module switches and idle times
    /// follow the client app without a restart. Cheap next to loading or running
    /// a model; done for every model request and `runtime.status`.
    pub fn reload_config(&self) -> Config {
        let config = Config::load().config;
        // Error messages follow a language change too.
        emberwick_core::i18n::init(&config);
        self.ocr
            .set_idle_unload(idle_unload(self.ocr.module, &config));
        self.stt
            .set_idle_unload(idle_unload(self.stt.module, &config));
        self.embed
            .set_idle_unload(idle_unload(self.embed.module, &config));
        self.index
            .vectors
            .set_idle_unload(idle_unload(self.index.vectors.module, &config));
        self.tts
            .service
            .set_idle_unload(idle_unload(self.tts.service.module, &config));
        self.wakeword
            .service
            .set_idle_unload(idle_unload(self.wakeword.service.module, &config));
        self.photos
            .set_idle_unload(idle_unload(self.photos.vision.module, &config));
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = config.clone();
        // Idle deadlines may have moved (a module switched off unloads now).
        self.changed();
        config
    }

    pub fn clients(&self) -> usize {
        self.clients.load(Ordering::SeqCst)
    }

    /// Something that affects idle unloading or exiting happened.
    pub fn changed(&self) {
        // SAFETY: own event.
        let _ = unsafe { SetEvent(self.changed.0) };
    }

    /// The connections that are still open.
    pub fn connections(&self) -> Vec<Arc<server::Conn>> {
        let mut list = self.connections.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|c| c.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).filter(|c| c.is_open()).collect()
    }

    fn active(&self) -> bool {
        self.clients() > 0
            || self.ocr.active()
            || self.stt.active()
            || self.embed.active()
            || self.index.vectors.active()
            || self.index.busy()
            || self.consents.open() > 0
            || self.tts.service.active()
            || self.wakeword.service.active()
            || self.wakeword.listening()
            || self.photos.active()
    }
}

/// A path from a request: absolute, because the runtime's working folder means
/// nothing to the client.
pub fn absolute_path(text: &str, field: &str) -> Result<PathBuf, RpcError> {
    let path = Path::new(text.trim());
    if text.trim().is_empty() || !path.is_absolute() {
        return Err(RpcError::invalid_params(emberwick_core::tr!(
            "„{field}“ muss ein absoluter Pfad sein.",
            "\"{field}\" must be an absolute path.",
            field = field
        )));
    }
    Ok(path.to_path_buf())
}

/// Listening instances. With two, a client that connects right after another
/// still finds a free instance before the main loop has replaced the first; simple
/// clients do not retry on `ERROR_PIPE_BUSY`.
const LISTENERS: usize = 2;
/// How long a new instance waits for one that is still exiting.
const HANDOVER: Duration = Duration::from_secs(3);

fn exit_grace() -> Duration {
    std::env::var(ENV_GRACE_MS)
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(EXIT_GRACE)
}

/// `Local\<pipe name>`: per session, and per pipe so test runtimes do not collide.
fn mutex_name(pipe: &str) -> String {
    let name = pipe.rsplit('\\').next().unwrap_or(pipe);
    format!("{}{name}", app::RUNTIME_MUTEX_PREFIX)
}

/// Owns the single-instance mutex until dropped.
struct Instance(OwnedHandle);

impl Instance {
    /// `None` if another runtime serves the pipe (and is not about to exit).
    fn acquire(pipe: &str) -> windows::core::Result<Option<Instance>> {
        // SAFETY: plain call with a valid name.
        let mutex =
            OwnedHandle(unsafe { CreateMutexW(None, false, &HSTRING::from(mutex_name(pipe)))? });
        // An instance that is exiting releases the mutex within moments; one that
        // keeps it serves the pipe, and this one is not needed.
        // SAFETY: own handle.
        let wait = unsafe { WaitForSingleObject(mutex.0, HANDOVER.as_millis() as u32) };
        Ok((wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED).then_some(Instance(mutex)))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: owned by this thread since `acquire`.
        let _ = unsafe { ReleaseMutex(self.0.0) };
    }
}

/// `--runtime`: serves the pipe until there are no clients and no loaded models.
/// Exit code 0 also when another instance already serves the pipe.
///
/// Call it first thing in `main`, before any other thread starts: the installed runtime
/// clears the development overrides from its environment ([`ignore_overrides_if_installed`]).
pub fn run() -> i32 {
    let ignored = ignore_overrides_if_installed();
    emberwick_core::files::init(emberwick_core::files::Role::Runtime);
    // Started through the link (`emberwick-runtime:`), it inherits the working folder
    // of whatever opened the link; clients start it in its own folder. It must not keep
    // another program's folder in use. The roots are registered with absolute paths
    // already, and no other thread runs yet.
    if let Some(dir) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        #[allow(clippy::disallowed_methods)]
        // fsguard: allow(working folder only, so the runtime does not keep another program's folder in use)
        let _ = std::env::set_current_dir(dir);
    }
    if !ignored.is_empty() {
        warn!(
            "Installierte Laufzeit: Entwickler-Variablen ignoriert: {}",
            ignored.join(", ")
        );
    }
    let pipe = emberwick_core::paths::runtime_pipe();
    let instance = match Instance::acquire(&pipe) {
        Ok(Some(i)) => i,
        Ok(None) => {
            info!("Laufzeit läuft schon für {pipe}");
            return 0;
        }
        Err(e) => {
            error!("Laufzeit: Einzelinstanz-Sperre fehlgeschlagen: {e}");
            return 1;
        }
    };
    info!(
        "Laufzeit gestartet (PID {}, Version {}) für {pipe}",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    );
    let loaded = Config::load();
    for problem in &loaded.problems {
        warn!("Einstellungen: {problem}");
    }
    emberwick_core::i18n::init(&loaded.config);
    let state = match State::new(loaded.config) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            error!("Laufzeit konnte nicht starten: {e}");
            return 1;
        }
    };
    let code = serve(&pipe, &state);
    // Stopped accepting before: the mutex goes last, so a successor waits for it.
    drop(instance);
    code
}

/// The installed runtime (the program registered as `Path`) takes no `EMBERWICK_*`
/// variable from its environment, which comes from whichever client started it: they
/// would move its data, models or manager, or approve folders without asking. Removed
/// from the process, so the manager it starts does not inherit them either. Development
/// and test builds keep them. Returns the names it removed.
fn ignore_overrides_if_installed() -> Vec<String> {
    use emberwick_runtime_client::overrides;
    if !overrides::installed_as(app::RUNTIME_REG_PATH) {
        return Vec::new();
    }
    // SAFETY: `run` is called by `main` before any other thread exists (see its docs).
    unsafe { overrides::remove_overrides() }
}

/// Opens the listening instances. `first`: none of ours exists, so the name must
/// be free; otherwise someone else (another user, a squatter) owns it.
fn listen(pipe: &str, first: bool) -> windows::core::Result<Vec<Listener>> {
    let mut listeners = vec![Listener::new(pipe, first)?];
    while listeners.len() < LISTENERS {
        match Listener::new(pipe, false) {
            Ok(l) => listeners.push(l),
            Err(e) => {
                warn!("Weitere Instanz der Laufzeit-Pipe fehlgeschlagen: {e}");
                break;
            }
        }
    }
    Ok(listeners)
}

fn serve(pipe: &str, state: &Arc<State>) -> i32 {
    let mut listeners = match listen(pipe, true) {
        Ok(l) => l,
        Err(e) => {
            error!("Laufzeit-Pipe {pipe} nicht verfügbar: {e}");
            return 1;
        }
    };
    info!(
        "Laufzeit-Pipe bereit; {}",
        memory::current().map(|m| m.to_string()).unwrap_or_default()
    );
    let grace = exit_grace();
    let mut idle_since: Option<Instant> = None;

    loop {
        let now = Instant::now();
        let mut deadline = [
            state.ocr.deadline(),
            state.stt.deadline(),
            state.embed.deadline(),
            state.index.vectors.deadline(),
            state.tts.service.deadline(),
            state.wakeword.service.deadline(),
            state.photos.vision.deadline(),
            state.photos.text.deadline(),
        ]
        .into_iter()
            .flatten()
            .min();
        if state.active() {
            idle_since = None;
        } else {
            let exit_at = *idle_since.get_or_insert(now) + grace;
            deadline = Some(deadline.map_or(exit_at, |d| d.min(exit_at)));
        }
        let timeout = deadline.map_or(INFINITE, |d| {
            // A short floor: an unload that has to wait for a lock is retried
            // without spinning.
            d.saturating_duration_since(now)
                .max(Duration::from_millis(10))
                .as_millis()
                .min(u32::MAX as u128 - 1) as u32
        });
        let mut handles: Vec<HANDLE> = listeners.iter().map(Listener::event).collect();
        handles.push(state.changed.0);
        // SAFETY: the events stay open for the duration of the wait.
        let woke = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
        if woke == WAIT_FAILED {
            error!(
                "Warten fehlgeschlagen: {}",
                windows::core::Error::from_thread()
            );
            return 1;
        }
        let index = woke.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if woke != WAIT_TIMEOUT && index < listeners.len() {
            let client = listeners[index].accept();
            if !listeners[index].listening() {
                listeners.swap_remove(index);
            }
            if let Some(client) = client {
                serve_client(client, state);
            }
            if listeners.is_empty() {
                // Clients are connected, so the name is ours: not `first`.
                match listen(pipe, false) {
                    Ok(l) => listeners = l,
                    Err(e) => {
                        error!("Laufzeit-Pipe lässt sich nicht neu öffnen: {e}");
                        return 1;
                    }
                }
            }
        }

        let now = Instant::now();
        for service in [
            &state.ocr as &dyn Unload,
            &state.stt,
            &state.embed,
            &state.index.vectors,
            &state.tts.service,
            &state.wakeword.service,
            &state.photos.vision,
            &state.photos.text,
        ] {
            if service.unload_if_idle(now) {
                info!(
                    "{} entladen; {}",
                    service.name(),
                    memory::current().map(|m| m.to_string()).unwrap_or_default()
                );
            }
        }
        if state.active() {
            continue;
        }
        let since = *idle_since.get_or_insert(now);
        if now < since + grace {
            continue;
        }
        // Stop accepting first, without cutting off a client that connects right now
        // (`pipe::stop`). One that connected in the meantime is served and the
        // runtime keeps going; otherwise the pipe name is gone now, and a client that
        // arrives from here on starts the next instance.
        let late = pipe::stop(std::mem::take(&mut listeners));
        if late.is_empty() {
            break;
        }
        info!("Kurz vor dem Beenden kam noch ein Client; Laufzeit bleibt");
        for client in late {
            serve_client(client, state);
        }
        idle_since = None;
        match listen(pipe, false) {
            Ok(l) => listeners = l,
            Err(e) => {
                error!("Laufzeit-Pipe lässt sich nicht neu öffnen: {e}");
                return 1;
            }
        }
    }
    info!("Laufzeit beendet sich (keine Clients, keine Modelle geladen)");
    0
}

/// Lets the main loop unload all services through one list.
trait Unload {
    fn name(&self) -> &'static str;
    fn unload_if_idle(&self, now: Instant) -> bool;
}

impl<E> Unload for Service<E> {
    fn name(&self) -> &'static str {
        self.module.name_de
    }

    fn unload_if_idle(&self, now: Instant) -> bool {
        Service::unload_if_idle(self, now)
    }
}

/// Starts the thread that serves one connected client.
fn serve_client(pipe: OwnedHandle, state: &Arc<State>) {
    let mut client_pid = 0u32;
    // SAFETY: connected pipe instance; 0 if Windows cannot tell.
    let _ = unsafe { GetNamedPipeClientProcessId(pipe.0, &mut client_pid) };
    let id = state.next_connection.fetch_add(1, Ordering::Relaxed);
    let conn = Arc::new(server::Conn::new(pipe, id, client_pid));
    state.clients.fetch_add(1, Ordering::SeqCst);
    state
        .connections
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Arc::downgrade(&conn));
    let thread_state = state.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("client-{id}"))
        .stack_size(CONNECTION_STACK)
        .spawn(move || {
            server::serve(conn, thread_state.clone());
            thread_state.clients.fetch_sub(1, Ordering::SeqCst);
            thread_state.changed();
        });
    if let Err(e) = spawned {
        warn!("Client-Thread fehlgeschlagen: {e}");
        state.clients.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mutex_follows_the_pipe_name() {
        assert_eq!(
            mutex_name(r"\\.\pipe\Emberwick.Runtime.754cd07360a89ac4"),
            r"Local\Emberwick.Runtime.754cd07360a89ac4"
        );
        assert_eq!(mutex_name(r"\\.\pipe\Test.1"), r"Local\Test.1");
    }
}
