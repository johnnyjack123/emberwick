//! The `index` module: semantic search over folders of notes that the user
//! approved for a program (`index.*` methods, `docs/runtime-api.md`).
//!
//! - Every folder gets one SQLite database under the runtime's `index\` folder
//!   ([`db`]); [`registry`] keeps the folders and the programs each is approved for.
//! - There is no file watcher: while a folder is indexed, a scheduled task starts
//!   a sync every 15 minutes on mains power ([`SyncTask`]); `index.sync` starts one
//!   at once. Syncs run one after another on a worker thread ([`sync`]).
//! - A search never syncs first; every result names the time of its index's last
//!   completed sync. Vectors stay in memory between searches and are dropped after
//!   the module's idle time ([`search`]).

pub mod chunk;
pub mod db;
pub mod registry;
pub mod search;
pub mod sync;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use emberwick_core::config::Config;
use emberwick_core::{files, info, tr, warn};
use emberwick_models::modules::Module;
use emberwick_runtime_client::protocol::code;

use crate::consent::{self, Outcome};
use crate::embed;
use crate::power::{Eco, Power};
use crate::rpc::{Params, RpcError};
use crate::server::Conn;
use crate::service::Service;
use crate::{State, modules};
use registry::{App, Folder, Registry};
use search::{Mode, Vectors};

/// How often the scheduled task syncs.
pub const SYNC_EVERY_MINUTES: u32 = 15;
/// `off`: no scheduled task (tests; also for a runtime that should never be woken).
pub const ENV_TASK: &str = "EMBERWICK_INDEX_TASK";
/// Longest query in characters.
const MAX_QUERY_CHARS: usize = 2000;
/// Progress notifications at most this often per sync, besides phase changes.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);

/// The scheduled task that wakes the runtime; a trait so tests never register one.
pub trait SyncTask: Send + Sync {
    fn ensure(&self) -> Result<(), String>;
    fn remove(&self) -> Result<(), String>;
    fn is_registered(&self) -> bool;
}

/// The real task in the Task Scheduler.
pub struct SchedulerTask;

impl SyncTask for SchedulerTask {
    fn ensure(&self) -> Result<(), String> {
        let (folder, name) = emberwick_core::sched::index_task();
        if emberwick_core::sched::exists(&folder, &name)? {
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        emberwick_core::sched::register(&emberwick_core::sched::TaskSpec {
            folder: &folder,
            name: &name,
            exe: &exe,
            args: emberwick_core::app::ARG_INDEX_SYNC,
            every_minutes: SYNC_EVERY_MINUTES,
            description: "Hält die Suchindizes der Emberwick Runtime aktuell (nur am Netzteil). \
                          Keeps the search indexes of Emberwick Runtime current (only on mains power).",
        })?;
        info!("Aufgabe für den Indexabgleich angelegt ({folder}\\{name}, {})", exe.display());
        Ok(())
    }

    fn remove(&self) -> Result<(), String> {
        let (folder, name) = emberwick_core::sched::index_task();
        if emberwick_core::sched::unregister(&folder, &name)? {
            info!("Aufgabe für den Indexabgleich entfernt");
        }
        Ok(())
    }

    fn is_registered(&self) -> bool {
        let (folder, name) = emberwick_core::sched::index_task();
        emberwick_core::sched::exists(&folder, &name).unwrap_or(false)
    }
}

/// No task at all (`EMBERWICK_INDEX_TASK=off`).
pub struct NoTask;

impl SyncTask for NoTask {
    fn ensure(&self) -> Result<(), String> {
        Ok(())
    }
    fn remove(&self) -> Result<(), String> {
        Ok(())
    }
    fn is_registered(&self) -> bool {
        false
    }
}

pub fn task_from_env() -> Box<dyn SyncTask> {
    match std::env::var(ENV_TASK).as_deref() {
        Ok("off") => Box::new(NoTask),
        _ => Box::new(SchedulerTask),
    }
}

/// Loaded vectors by index id, with the generation they were loaded at.
pub type Cache = HashMap<String, (u64, Arc<Vectors>)>;

#[derive(Default)]
struct Jobs {
    queue: VecDeque<String>,
    running: Option<Running>,
    worker: bool,
    /// Indexes whose running sync should stop (removed meanwhile).
    cancel: HashSet<String>,
    /// The last finished sync per index: when, and its report.
    last: HashMap<String, (i64, Value)>,
}

#[derive(Clone)]
struct Running {
    id: String,
    phase: sync::Phase,
    done: usize,
    total: usize,
}

pub struct Index {
    dir: PathBuf,
    pub registry: Mutex<Registry>,
    pub consents: consent::Consents,
    pub vectors: Service<Cache>,
    generations: Mutex<HashMap<String, u64>>,
    jobs: Mutex<Jobs>,
    pub power: Box<dyn Power>,
    pub eco: Eco,
    pub task: Box<dyn SyncTask>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Index {
    pub fn new(module: &'static Module, idle: Duration, power: Box<dyn Power>, task: Box<dyn SyncTask>) -> Self {
        let dir = emberwick_core::paths::index_dir();
        Self {
            registry: Mutex::new(Registry::load(&dir)),
            dir,
            consents: consent::Consents::default(),
            vectors: Service::new(module, idle),
            generations: Mutex::new(HashMap::new()),
            jobs: Mutex::new(Jobs::default()),
            power,
            eco: Eco::default(),
            task,
        }
    }

    /// A sync is running or waiting, or a consent request is open: do not exit.
    pub fn busy(&self) -> bool {
        let jobs = lock(&self.jobs);
        jobs.worker || !jobs.queue.is_empty() || self.consents.open() > 0
    }

    fn generation(&self, id: &str) -> u64 {
        lock(&self.generations).get(id).copied().unwrap_or(0)
    }

    fn bump(&self, id: &str) {
        *lock(&self.generations).entry(id.to_string()).or_default() += 1;
    }

    fn db_path(&self, id: &str) -> PathBuf {
        db::db_path(&self.dir, id)
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

fn not_approved() -> RpcError {
    RpcError::new(
        code::NOT_APPROVED,
        tr!(
            "Dieser Ordner ist für dieses Programm nicht freigegeben.",
            "This folder isn't shared with this program."
        ),
    )
}

fn internal(e: impl std::fmt::Display) -> RpcError {
    RpcError::failed(e.to_string())
}

fn check_enabled(cfg: &Config) -> Result<(), RpcError> {
    if cfg.runtime.index.enabled {
        return Ok(());
    }
    Err(RpcError::new(
        code::MODULE_DISABLED,
        tr!(
            "Das Modul „Semantische Suche“ ist in den Einstellungen abgeschaltet (Lokale KI-Laufzeit).",
            "The module \"Semantic search\" is turned off in the settings (Local AI runtime)."
        ),
    )
    .with_data(json!({ "module": "index" })))
}

/// The folder a request names, as an approved one of `app`'s: by `index` id or by
/// `folder` path (the folder itself or a folder inside it, which then becomes a
/// path filter).
fn resolve(reg: &Registry, app: &App, p: &Params) -> Result<Vec<(Folder, Option<String>)>, RpcError> {
    if let Some(id) = p.str("index")? {
        let f = reg.by_id(id).filter(|f| f.approved_for(app)).ok_or_else(not_approved)?;
        return Ok(vec![(f.clone(), None)]);
    }
    if let Some(path) = p.str("folder")? {
        let path = crate::absolute_path(path, "folder")?;
        for f in reg.for_app(app) {
            if registry::is_within(&path, &f.path) {
                let prefix = relative(&path, &f.path);
                return Ok(vec![(f.clone(), prefix)]);
            }
        }
        return Err(not_approved());
    }
    Ok(reg.for_app(app).into_iter().map(|f| (f.clone(), None)).collect())
}

/// `inner` relative to `outer`, `/`-separated; `None` if they are the same folder.
fn relative(inner: &Path, outer: &Path) -> Option<String> {
    let (i, o) = (registry::normalize(inner), registry::normalize(outer));
    let rest = i.strip_prefix(o.trim_end_matches('\\'))?.trim_start_matches('\\');
    // Lower case on purpose: the filter compares without case.
    (!rest.is_empty()).then(|| rest.replace('\\', "/"))
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

fn describe(state: &State, f: &Folder) -> Value {
    let mut v = json!({
        "index": f.id,
        "path": f.path.display().to_string(),
        "added_ms": f.added_ms,
    });
    let path = state.index.db_path(&f.id);
    // Only an index that exists: a listing must not create one.
    if files::is_file(&path)
        && let Ok(db) = db::Db::open(&path)
        && let Ok(c) = db.counts()
    {
        // With SQLite's write-ahead log, which holds recent changes until a checkpoint.
        v["db_bytes"] = json!(["", "-wal"]
            .iter()
            .filter_map(|suffix| {
                let mut name = path.as_os_str().to_owned();
                name.push(suffix);
                files::metadata(PathBuf::from(name)).ok().map(|m| m.size)
            })
            .sum::<u64>());
        v["files"] = json!(c.files);
        v["chunks"] = json!(c.chunks);
        v["embedded"] = json!(c.embedded);
        v["pending_chunks"] = json!(c.chunks - c.embedded);
        v["pending_files"] = json!(db.meta_i64(db::key::PENDING_FILES).unwrap_or(0));
        v["model"] = json!(db.meta(db::key::MODEL).ok().flatten());
        v["synced_at"] = json!(db.meta_i64(db::key::SYNCED_AT));
        v["scanned_at"] = json!(db.meta_i64(db::key::SCANNED_AT));
    }
    let jobs = lock(&state.index.jobs);
    let state_word = match &jobs.running {
        Some(r) if r.id == f.id => {
            v["sync"] = json!({ "phase": r.phase.as_str(), "done": r.done, "total": r.total });
            "syncing"
        }
        _ if jobs.queue.contains(&f.id) => "queued",
        _ if v["scanned_at"].is_null() => "new",
        _ if v["pending_files"].as_u64().unwrap_or(0) > 0 || v["pending_chunks"].as_u64().unwrap_or(0) > 0 => "pending",
        _ => "ready",
    };
    v["state"] = json!(state_word);
    if let Some((at, report)) = jobs.last.get(&f.id) {
        v["last_sync"] = json!({ "finished_at": at, "report": report });
    }
    v
}

/// `index.list`: the folders approved for the calling program.
pub fn list(state: &State, conn: &Conn) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    check_enabled(&cfg)?;
    let app = conn.app();
    let folders: Vec<Folder> = lock(&state.index.registry).for_app(&app).into_iter().cloned().collect();
    Ok(json!({
        "indexes": folders.iter().map(|f| describe(state, f)).collect::<Vec<_>>(),
    }))
}

/// `index.status`: one index in detail, plus what the sync depends on.
pub fn status(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    check_enabled(&cfg)?;
    let p = Params::new(params);
    let app = conn.app();
    let targets = {
        let reg = lock(&state.index.registry);
        if !p.has("index") && !p.has("folder") {
            return Err(RpcError::invalid_params(tr!(
                "„index“ oder „folder“ fehlt.",
                "\"index\" or \"folder\" is missing."
            )));
        }
        resolve(&reg, &app, &p)?
    };
    let (f, _) = &targets[0];
    let mut v = describe(state, f);
    v["on_ac_power"] = json!(state.index.power.on_ac());
    v["scheduled"] = json!(state.index.task.is_registered());
    v["embed_model"] = json!(embed::spec(cfg.runtime.embed.model).name);
    v["model_ready"] = json!(modules::check(state.embed.module, &cfg).is_ok());
    Ok(v)
}

// ---------------------------------------------------------------------------
// Adding and removing folders
// ---------------------------------------------------------------------------

/// Folders the runtime refuses to index whoever asks: a drive root, and anything
/// that overlaps the runtime's own data (its databases would index themselves).
fn refuse_folder(path: &Path) -> Result<(), RpcError> {
    let data = emberwick_core::paths::data_dir();
    let root = path.parent().is_none();
    if root || registry::is_within(path, &data) || registry::is_within(&data, path) {
        return Err(RpcError::invalid_params(tr!(
            "{path} lässt sich nicht indexieren: ein Laufwerk als Ganzes oder ein Ordner mit den Daten der Laufzeit.",
            "{path} can't be indexed: a whole drive or a folder holding the runtime's data.",
            path = path.display()
        )));
    }
    Ok(())
}

fn launch_manager(id: &str) -> Result<(), String> {
    let exe = consent::manager_exe().ok_or("keine Laufzeit-Verwaltung installiert")?;
    if files::probe(&exe) != Some(files::Kind::File) {
        return Err(format!("{} fehlt", exe.display()));
    }
    let args = format!("{} {id}", emberwick_core::app::ARG_CONSENT);
    let pid = emberwick_runtime_client::spawn_program(&exe, &args, Default::default())
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    // The asking client may have handed the foreground to the runtime (the Rust client
    // does); pass it on, so the dialog opens in front instead of only flashing.
    // SAFETY: plain call with a process id; fails harmlessly without the right.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid) };
    Ok(())
}

/// `index.add_folder`: approves a folder for the calling program, asking the user
/// first, and starts its first sync. Waits while the user decides.
pub fn add_folder(state: &Arc<State>, conn: &Arc<Conn>, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    check_enabled(&cfg)?;
    let p = Params::new(params);
    let path = crate::absolute_path(p.str("path")?.unwrap_or_default(), "path")?;
    refuse_folder(&path)?;
    // Must be a folder this process can read at all.
    let grant = files::grant_index_folder(&path).map_err(|e| {
        RpcError::invalid_input(tr!(
            "{path} ist kein lesbarer Ordner: {e}",
            "{path} isn't a readable folder: {e}",
            path = path.display(),
            e = e
        ))
    })?;
    let path = files::long_path(grant.path());
    drop(grant);
    let app = conn.app();
    let already = lock(&state.index.registry)
        .by_path(&path)
        .is_some_and(|f| f.approved_for(&app));
    let via = if already {
        None
    } else if consent::dev_auto_approve() {
        warn!(
            "{} ist gesetzt: {} für „{}“ ({}) ohne Rückfrage freigegeben",
            consent::ENV_DEV_AUTO_APPROVE,
            path.display(),
            app.name,
            app.exe
        );
        Some(registry::VIA_DEV)
    } else {
        let outcome = state.index.consents.ask(
            &app,
            &path,
            consent::timeout(),
            launch_manager,
            || conn.is_open(),
        );
        match outcome {
            Outcome::Allowed => Some(registry::VIA_CONSENT),
            Outcome::Denied => {
                return Err(RpcError::new(
                    code::CONSENT_DENIED,
                    tr!(
                        "Der Zugriff auf {path} wurde nicht erlaubt.",
                        "Access to {path} was not allowed.",
                        path = path.display()
                    ),
                ));
            }
            Outcome::Timeout | Outcome::Cancelled => {
                return Err(RpcError::new(
                    code::CONSENT_TIMEOUT,
                    tr!(
                        "Keine Antwort auf die Freigabe von {path}.",
                        "No answer to the request for {path}.",
                        path = path.display()
                    ),
                ));
            }
            Outcome::Unavailable => {
                return Err(RpcError::new(
                    code::CONSENT_UNAVAILABLE,
                    tr!(
                        "Freigaben brauchen die {name}-Verwaltung; sie ist nicht installiert.",
                        "Sharing folders needs the {name} manager, which isn't installed.",
                        name = emberwick_core::app::RUNTIME_DISPLAY_NAME
                    ),
                ));
            }
            Outcome::Busy => {
                return Err(RpcError::new(
                    code::BUSY,
                    tr!(
                        "Zu viele offene Freigabe-Anfragen.",
                        "Too many open sharing requests."
                    ),
                ));
            }
        }
    };
    let (folder, created) = {
        let mut reg = lock(&state.index.registry);
        let (folder, created) = reg.approve(&path, &app, via.unwrap_or(registry::VIA_CONSENT), sync::now_ms());
        if via.is_some() {
            reg.save().map_err(internal)?;
            info!("{} für „{}“ ({}) freigegeben", path.display(), app.name, app.exe);
        }
        (folder, created)
    };
    if let Err(e) = state.index.task.ensure() {
        warn!("Aufgabe für den Indexabgleich: {e}");
    }
    enqueue(state, std::slice::from_ref(&folder.id));
    let mut v = describe(state, &folder);
    v["created"] = json!(created);
    v["approved"] = json!(if via.is_some() { "now" } else { "before" });
    Ok(v)
}

/// After approvals were taken back: a folder nobody uses loses its database, and
/// with the last folder the scheduled task goes.
fn after_revoke(state: &State, id: &str, folder_removed: bool) {
    if !folder_removed {
        return;
    }
    {
        let mut jobs = lock(&state.index.jobs);
        jobs.queue.retain(|q| q != id);
        jobs.last.remove(id);
        if jobs.running.as_ref().is_some_and(|r| r.id == id) {
            // The worker deletes the database when the sync has stopped.
            jobs.cancel.insert(id.to_string());
        } else if let Err(e) = db::delete(&state.index.dir, id) {
            warn!("Index {id} lässt sich nicht löschen: {e}");
        }
    }
    state.index.bump(id);
    // The new generation already keeps its vectors from being used; free them too,
    // without loading the cache only to empty it (that would keep the runtime up).
    if state.index.vectors.snapshot().state == crate::service::State::Loaded {
        let _ = state.index.vectors.run("vectors", || Ok(Cache::new()), |c| {
            c.remove(id);
            Ok(())
        });
    }
    if lock(&state.index.registry).folders.is_empty()
        && let Err(e) = state.index.task.remove()
    {
        warn!("Aufgabe für den Indexabgleich: {e}");
    }
}

/// `index.remove`: the calling program gives up a folder.
pub fn remove(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let app = conn.app();
    let (id, revoked) = {
        let mut reg = lock(&state.index.registry);
        let targets = if p.has("index") || p.has("folder") {
            resolve(&reg, &app, &p)?
        } else {
            return Err(RpcError::invalid_params(tr!(
                "„index“ oder „folder“ fehlt.",
                "\"index\" or \"folder\" is missing."
            )));
        };
        let id = targets[0].0.id.clone();
        let revoked = reg.revoke(&id, Some(&app)).ok_or_else(not_approved)?;
        reg.save().map_err(internal)?;
        (id, revoked)
    };
    info!("Index {id}: „{}“ gibt den Ordner ab", app.name);
    after_revoke(state, &id, revoked.folder_removed);
    Ok(json!({ "index": id, "removed": true, "index_deleted": revoked.folder_removed }))
}

// ---------------------------------------------------------------------------
// Sync
// ---------------------------------------------------------------------------

/// `index.sync`: starts a sync of the program's folders (or one of them) and returns
/// at once; `index.progress` reports. `all` syncs every indexed folder (what the
/// scheduled task asks for) and reveals nothing about them.
pub fn sync_request(state: &Arc<State>, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    check_enabled(&cfg)?;
    let p = Params::new(params);
    if p.bool("all")?.unwrap_or(false) {
        let ids: Vec<String> = lock(&state.index.registry).folders.iter().map(|f| f.id.clone()).collect();
        if ids.is_empty() {
            // A task left behind (the registry was reset by hand): nothing to wake for.
            if let Err(e) = state.index.task.remove() {
                warn!("Aufgabe für den Indexabgleich: {e}");
            }
        }
        let queued = enqueue(state, &ids);
        return Ok(json!({ "queued": queued }));
    }
    let app = conn.app();
    let ids: Vec<String> = {
        let reg = lock(&state.index.registry);
        match p.str("index")? {
            // The manager's "Sync now": any indexed folder, it has none of its own.
            Some(id) if p.bool("any_app")?.unwrap_or(false) => {
                require_manager(conn)?;
                let f = reg.by_id(id).ok_or_else(|| {
                    RpcError::new(code::NOT_FOUND, tr!("Diesen Index gibt es nicht.", "No such index."))
                })?;
                vec![f.id.clone()]
            }
            _ => resolve(&reg, &app, &p)?.into_iter().map(|(f, _)| f.id).collect(),
        }
    };
    let queued = enqueue(state, &ids);
    Ok(json!({ "queued": queued, "indexes": ids }))
}

/// Queues syncs and starts the worker if it is not running. Returns how many were
/// queued (one already waiting or running is not queued twice).
pub fn enqueue(state: &Arc<State>, ids: &[String]) -> usize {
    let mut jobs = lock(&state.index.jobs);
    let mut n = 0;
    for id in ids {
        if !jobs.queue.contains(id) {
            jobs.queue.push_back(id.clone());
            n += 1;
        }
    }
    if !jobs.worker && !jobs.queue.is_empty() {
        jobs.worker = true;
        let worker_state = state.clone();
        let spawned = std::thread::Builder::new()
            .name("index-sync".into())
            .spawn(move || worker(worker_state));
        if let Err(e) = spawned {
            warn!("Abgleich-Thread fehlgeschlagen: {e}");
            jobs.worker = false;
        }
    }
    drop(jobs);
    state.changed();
    n
}

fn worker(state: Arc<State>) {
    let _background = crate::power::BackgroundThread::begin();
    loop {
        let id = {
            let mut jobs = lock(&state.index.jobs);
            match jobs.queue.pop_front() {
                Some(id) => {
                    jobs.running = Some(Running {
                        id: id.clone(),
                        phase: sync::Phase::Scan,
                        done: 0,
                        total: 0,
                    });
                    id
                }
                None => {
                    jobs.worker = false;
                    break;
                }
            }
        };
        sync_one(&state, &id);
        let mut jobs = lock(&state.index.jobs);
        jobs.running = None;
        if jobs.cancel.remove(&id)
            && lock(&state.index.registry).by_id(&id).is_none()
            && let Err(e) = db::delete(&state.index.dir, &id)
        {
            warn!("Index {id} lässt sich nicht löschen: {e}");
        }
    }
    // Started by the scheduled task, nobody needs the model afterwards; a client
    // that does keeps it loaded anyway.
    if state.clients() == 0 && state.embed.unload_unused() {
        info!("Einbettungsmodell nach dem Abgleich entladen");
    }
    state.changed();
}

/// The embedding model behind the `embed` service, for the sync.
struct ServiceModel<'a> {
    state: &'a State,
    cfg: Config,
}

impl sync::Model for ServiceModel<'_> {
    fn id(&self) -> String {
        embed::key(&self.cfg)
    }

    fn chunk(&mut self, file_title: &str, text: &str, markdown: bool) -> Result<(chunk::NoteMeta, Vec<chunk::Chunk>), String> {
        let cfg = &self.cfg;
        self.state
            .embed
            .run(&embed::key(cfg), || embed::load(cfg), |e| {
                Ok(chunk::chunk_note(file_title, text, markdown, &chunk::PARAMS, &e.tok))
            })
            .map(|r| r.value)
            .map_err(|e| e.message)
    }

    fn doc_text(&self, title: &str, text: &str) -> String {
        embed::spec(self.cfg.runtime.embed.model).doc_text(title, text)
    }

    fn embed(&mut self, doc_text: &str) -> Result<Vec<f32>, String> {
        let cfg = &self.cfg;
        self.state
            .embed
            .run(&embed::key(cfg), || embed::load(cfg), |e| e.embed(doc_text).map(|(v, _)| v))
            .map(|r| r.value)
            .map_err(|e| e.message)
    }
}

impl chunk::TokenCount for embed::Tokenizer {
    fn count(&self, text: &str) -> usize {
        embed::Tokenizer::count(self, text)
    }
}

fn sync_one(state: &Arc<State>, id: &str) {
    let Some(folder) = lock(&state.index.registry).by_id(id).cloned() else {
        return;
    };
    let cfg = state.reload_config();
    if !cfg.runtime.index.enabled {
        return;
    }
    let started = Instant::now();
    let finish = |report: Value| {
        lock(&state.index.jobs).last.insert(id.to_string(), (sync::now_ms(), report.clone()));
        notify(state, id, json!({ "index": id, "phase": "done", "report": report }));
    };
    let _grant = match files::grant_index_folder(&folder.path) {
        Ok(g) => g,
        Err(e) => {
            warn!("Index {id}: Ordner {} nicht lesbar: {e}", folder.path.display());
            finish(json!({ "error": "folder_unavailable", "message": e.to_string() }));
            return;
        }
    };
    if let Err(e) = files::create_dirs(&state.index.dir) {
        warn!("Indexordner: {e}");
    }
    let mut db = match db::Db::open(&state.index.db_path(id)) {
        Ok(db) => db,
        Err(e) => {
            warn!("Index {id}: Datenbank: {e}");
            finish(json!({ "error": "database", "message": e }));
            return;
        }
    };
    let _ = db.set_meta(db::key::FOLDER, &folder.path.display().to_string());
    if let Err(e) = state.index.task.ensure() {
        warn!("Aufgabe für den Indexabgleich: {e}");
    }
    let model_ready = cfg.runtime.embed.enabled && modules::check(state.embed.module, &cfg).is_ok();
    let mut model = ServiceModel { state, cfg };
    // Efficiency mode only while there is work for the model.
    let _eco = (model_ready && state.index.power.on_ac()).then(|| state.index.eco.background());
    let mut last_note = Instant::now() - PROGRESS_EVERY;
    let mut last_phase = None;
    let mut progress = |phase: sync::Phase, done: usize, total: usize| {
        if let Some(r) = lock(&state.index.jobs).running.as_mut() {
            (r.phase, r.done, r.total) = (phase, done, total);
        }
        if last_phase != Some(phase) || last_note.elapsed() >= PROGRESS_EVERY || done == total {
            last_phase = Some(phase);
            last_note = Instant::now();
            notify(
                state,
                id,
                json!({ "index": id, "phase": phase.as_str(), "done": done, "total": total }),
            );
        }
    };
    let mut changed = || state.index.bump(id);
    let cancel = || lock(&state.index.jobs).cancel.contains(id);
    let hooks = sync::Hooks {
        power: &*state.index.power,
        cancel: &cancel,
        progress: &mut progress,
        changed: &mut changed,
    };
    let result = sync::run(
        &mut db,
        &folder.path,
        model_ready.then_some(&mut model as &mut dyn sync::Model),
        hooks,
    );
    match result {
        Ok(r) => {
            info!(
                "Index {id}: {} Dateien, {} neu, {} geändert, {} umbenannt, {} entfernt, {} Chunks eingebettet, \
                 {} offen{} in {} ms",
                r.files,
                r.added,
                r.changed,
                r.renamed,
                r.removed,
                r.chunks_embedded,
                r.pending_chunks + r.pending_files as u64,
                r.stopped.map(|s| format!(" (gestoppt: {})", s.as_str())).unwrap_or_default(),
                started.elapsed().as_millis()
            );
            finish(r.to_json());
        }
        Err(e) => {
            warn!("Index {id}: Abgleich fehlgeschlagen: {e}");
            finish(json!({ "error": "sync", "message": e }));
        }
    }
    state.index.bump(id);
}

/// Sends `index.progress` to every connection whose program may see this index.
fn notify(state: &State, id: &str, params: Value) {
    // Not under the registry lock: a client that does not read must not stall it.
    let Some(folder) = lock(&state.index.registry).by_id(id).cloned() else {
        return;
    };
    for conn in state.connections() {
        if folder.approved_for(&conn.app()) {
            conn.send(&crate::rpc::notification(
                emberwick_runtime_client::protocol::method::INDEX_PROGRESS,
                params.clone(),
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

/// `index.search`.
pub fn search_request(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    check_enabled(&cfg)?;
    let p = Params::new(params);
    let query = p.str("query")?.unwrap_or_default().trim();
    if query.is_empty() {
        return Err(RpcError::invalid_params(tr!("„query“ fehlt.", "\"query\" is missing.")));
    }
    let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
    let mode = match p.str("mode")? {
        None => Mode::Semantic,
        Some(m) => Mode::parse(m).ok_or_else(|| {
            RpcError::invalid_params(tr!(
                "„mode“ ist „semantic“, „hybrid“ oder „keyword“, nicht „{m}“.",
                "\"mode\" is \"semantic\", \"hybrid\" or \"keyword\", not \"{m}\".",
                m = m
            ))
        })?,
    };
    let k = p.u32("k", 1..=100)?.unwrap_or(10) as usize;
    let per_note = p.bool("per_note")?.unwrap_or(true);
    let kind = match p.str("kind")? {
        None => None,
        Some("note") => Some("note".to_string()),
        Some(other) => {
            return Err(RpcError::invalid_params(tr!(
                "„kind“ kennt nur „note“, nicht „{other}“.",
                "\"kind\" only knows \"note\", not \"{other}\".",
                other = other
            )));
        }
    };
    let extra_prefix = p.str("path_prefix")?.map(|s| s.replace('\\', "/").trim_matches('/').to_lowercase());
    let app = conn.app();
    let targets = {
        let reg = lock(&state.index.registry);
        resolve(&reg, &app, &p)?
    };
    let _interactive = state.index.eco.interactive();

    // The query vector first: the model may need loading.
    let spec = embed::spec(cfg.runtime.embed.model);
    let started = Instant::now();
    let mut embed_ms = 0;
    let query_vec = if mode.needs_model() {
        if !cfg.runtime.embed.enabled {
            return Err(RpcError::new(
                code::MODULE_DISABLED,
                tr!(
                    "Die Suche nach Bedeutung braucht das Modul „Einbettungen“; es ist abgeschaltet. „mode“: „keyword“ geht ohne.",
                    "Searching by meaning needs the \"Embeddings\" module, which is turned off. \"mode\": \"keyword\" works without it."
                ),
            ));
        }
        modules::check(state.embed.module, &cfg)?;
        let run = state.embed.run(&embed::key(&cfg), || embed::load(&cfg), |e| {
            e.embed(&spec.query_text(&query)).map(|(v, _)| v)
        })?;
        embed_ms = started.elapsed().as_millis() as u64;
        Some(run.value)
    } else {
        None
    };
    let model_id = spec.model_id();
    let searched = Instant::now();
    let mut results: Vec<Value> = Vec::new();
    let mut indexes: Vec<Value> = Vec::new();
    for (folder, folder_prefix) in &targets {
        let path = state.index.db_path(&folder.id);
        if !files::is_file(&path) {
            indexes.push(json!({ "index": folder.id, "path": folder.path.display().to_string(), "state": "new" }));
            continue;
        }
        let db = db::Db::open(&path).map_err(internal)?;
        let prefix = match (folder_prefix, &extra_prefix) {
            (Some(a), Some(b)) if !b.is_empty() => Some(format!("{a}/{b}")),
            (Some(a), _) => Some(a.clone()),
            (None, Some(b)) if !b.is_empty() => Some(b.clone()),
            _ => None,
        };
        let filter = search::Filter {
            path_prefix: prefix,
            kind: kind.clone(),
        };
        let allowed = search::allowed_files(&db, &filter).map_err(internal)?;
        let cand = search::candidates(k, per_note);
        let dense = match &query_vec {
            Some(q) => {
                let vectors = vectors_for(state, &folder.id, &db, &model_id, spec.dim)?;
                vectors.top(q, allowed.as_ref(), cand)
            }
            None => Vec::new(),
        };
        let ranked = match mode {
            Mode::Semantic => dense,
            Mode::Keyword => search::keyword(&db, &query, allowed.as_ref(), cand).map_err(internal)?,
            Mode::Hybrid => {
                let lexical = search::keyword(&db, &query, allowed.as_ref(), cand).map_err(internal)?;
                search::fuse(&dense, &lexical)
            }
        };
        let hits = search::hits(&db, &ranked, &query, per_note, k).map_err(internal)?;
        let synced_at = db.meta_i64(db::key::SYNCED_AT);
        let counts = db.counts().map_err(internal)?;
        indexes.push(json!({
            "index": folder.id,
            "path": folder.path.display().to_string(),
            "synced_at": synced_at,
            "scanned_at": db.meta_i64(db::key::SCANNED_AT),
            "pending_files": db.meta_i64(db::key::PENDING_FILES).unwrap_or(0),
            "pending_chunks": counts.chunks - counts.embedded,
        }));
        // A note deleted since the last sync is not offered.
        let grant = files::grant_index_folder(&folder.path).ok();
        for h in hits {
            let abs = folder.path.join(h.rel.replace('/', "\\"));
            if grant.is_some() && files::metadata(&abs).is_err() {
                continue;
            }
            results.push(json!({
                "path": abs.display().to_string(),
                "relative_path": h.rel,
                "title": h.title,
                "heading": h.heading,
                "line": h.line,
                "snippet": h.snippet,
                "score": h.score,
                "index": folder.id,
                "synced_at": synced_at,
            }));
        }
    }
    results.sort_by(|a, b| {
        let (x, y) = (a["score"].as_f64().unwrap_or(0.0), b["score"].as_f64().unwrap_or(0.0));
        y.total_cmp(&x)
    });
    results.truncate(k);
    state.changed();
    Ok(json!({
        "query": query,
        "mode": mode.as_str(),
        "model": if mode.needs_model() { Some(spec.name) } else { None },
        "results": results,
        "indexes": indexes,
        "timing_ms": { "embed": embed_ms, "search": searched.elapsed().as_millis() as u64 },
    }))
}

/// The index's vectors from memory, loaded again if a sync changed them.
fn vectors_for(state: &State, id: &str, db: &db::Db, model: &str, dim: usize) -> Result<Arc<Vectors>, RpcError> {
    let generation = state.index.generation(id);
    let run = state.index.vectors.run(
        "vectors",
        || Ok(Cache::new()),
        |cache| {
            if let Some((g, v)) = cache.get(id)
                && *g == generation
                && v.model == model
            {
                return Ok(v.clone());
            }
            let v = Arc::new(Vectors::load(db, model, dim).map_err(internal)?);
            cache.insert(id.to_string(), (generation, v.clone()));
            Ok(v)
        },
    )?;
    Ok(run.value)
}

// ---------------------------------------------------------------------------
// For the runtime manager
// ---------------------------------------------------------------------------

fn require_manager(conn: &Conn) -> Result<(), RpcError> {
    if consent::is_manager(&conn.exe) {
        return Ok(());
    }
    warn!("{} ist nicht die Laufzeit-Verwaltung: Anfrage abgelehnt", conn.exe);
    Err(RpcError::new(
        code::NOT_MANAGER,
        tr!(
            "Nur die {name}-Verwaltung darf das.",
            "Only the {name} manager may do this.",
            name = emberwick_core::app::RUNTIME_DISPLAY_NAME
        ),
    ))
}

fn consent_not_found() -> RpcError {
    RpcError::new(
        code::NOT_FOUND,
        tr!(
            "Diese Anfrage gibt es nicht (mehr).",
            "This request doesn't exist (any more)."
        ),
    )
}

/// `runtime.consent.list`.
pub fn consent_list(state: &State, conn: &Conn) -> Result<Value, RpcError> {
    require_manager(conn)?;
    Ok(json!({ "requests": state.index.consents.list() }))
}

/// `runtime.consent.get`.
pub fn consent_get(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    require_manager(conn)?;
    let p = Params::new(params);
    let id = p.str("id")?.unwrap_or_default();
    state.index.consents.get(id).ok_or_else(consent_not_found)
}

/// `runtime.consent.answer`.
pub fn consent_answer(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    require_manager(conn)?;
    let p = Params::new(params);
    let id = p.str("id")?.unwrap_or_default();
    let allow = p.bool("allow")?.ok_or_else(|| {
        RpcError::invalid_params(tr!("„allow“ fehlt.", "\"allow\" is missing."))
    })?;
    if !state.index.consents.answer(id, allow) {
        return Err(consent_not_found());
    }
    Ok(json!({ "id": id, "allow": allow }))
}

/// `runtime.approvals.list`: every indexed folder with the programs it is approved for.
pub fn approvals_list(state: &State, conn: &Conn) -> Result<Value, RpcError> {
    require_manager(conn)?;
    let folders: Vec<Folder> = lock(&state.index.registry).folders.clone();
    Ok(json!({
        "folders": folders.iter().map(|f| {
            let mut v = describe(state, f);
            v["apps"] = json!(f.apps.iter().map(|a| json!({
                "name": a.app.name,
                "exe": a.app.exe,
                "dir": a.app.dir(),
                "approved_ms": a.approved_ms,
                "via": a.via,
            })).collect::<Vec<_>>());
            v
        }).collect::<Vec<_>>(),
    }))
}

/// `runtime.approvals.revoke`: takes back one program's approval of a folder, or all.
pub fn approvals_revoke(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    require_manager(conn)?;
    let p = Params::new(params);
    let id = p.str("index")?.ok_or_else(|| {
        RpcError::invalid_params(tr!("„index“ fehlt.", "\"index\" is missing."))
    })?;
    let app = match params.get("app") {
        None | Some(Value::Null) => None,
        Some(v) => Some(App::from_json(v).ok_or_else(|| {
            RpcError::invalid_params(tr!(
                "„app“ braucht „name“ und „exe“.",
                "\"app\" needs \"name\" and \"exe\"."
            ))
        })?),
    };
    let revoked = {
        let mut reg = lock(&state.index.registry);
        let r = reg.revoke(id, app.as_ref()).ok_or_else(|| {
            RpcError::new(code::NOT_FOUND, tr!("Diesen Index gibt es nicht.", "No such index."))
        })?;
        reg.save().map_err(internal)?;
        r
    };
    info!("Verwaltung: {} Freigabe(n) von Index {id} entzogen", revoked.approvals);
    after_revoke(state, id, revoked.folder_removed);
    Ok(json!({ "index": id, "revoked": revoked.approvals, "index_deleted": revoked.folder_removed }))
}
