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
use crate::photos;
use crate::{State, modules};
use registry::{App, Content, Folder, Registry};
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

    pub(crate) fn generation(&self, id: &str) -> u64 {
        lock(&self.generations).get(id).copied().unwrap_or(0)
    }

    fn bump(&self, id: &str) {
        *lock(&self.generations).entry(id.to_string()).or_default() += 1;
    }

    pub(crate) fn db_path(&self, id: &str) -> PathBuf {
        db::db_path(&self.dir, id)
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

pub(crate) fn not_approved() -> RpcError {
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

pub(crate) fn check_enabled(cfg: &Config) -> Result<(), RpcError> {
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

/// As [`resolve`], but a `folder` reaches every approved folder around it (with a path
/// filter) and inside it: a photo folder inside a notes folder, or a parent folder of a
/// vault (Explorer's "Search with …"). Only for searching; `index.remove` must never
/// pick one of several.
fn resolve_search(reg: &Registry, app: &App, p: &Params) -> Result<Vec<(Folder, Option<String>)>, RpcError> {
    if p.has("index") || !p.has("folder") {
        return resolve(reg, app, p);
    }
    let path = crate::absolute_path(p.str("folder")?.unwrap_or_default(), "folder")?;
    let targets: Vec<_> = reg
        .for_app(app)
        .into_iter()
        .filter_map(|f| {
            if registry::is_within(&path, &f.path) {
                Some((f.clone(), relative(&path, &f.path)))
            } else if registry::is_within(&f.path, &path) {
                Some((f.clone(), None))
            } else {
                None
            }
        })
        .collect();
    if targets.is_empty() { Err(not_approved()) } else { Ok(targets) }
}

/// `inner` relative to `outer`, `/`-separated; `None` if they are the same folder.
pub(crate) fn relative(inner: &Path, outer: &Path) -> Option<String> {
    let (i, o) = (registry::normalize(inner), registry::normalize(outer));
    let rest = i.strip_prefix(o.trim_end_matches('\\'))?.trim_start_matches('\\');
    // Lower case on purpose: the filter compares without case.
    (!rest.is_empty()).then(|| rest.replace('\\', "/"))
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

/// A folder's status as seen by a program that may read `content` there.
fn describe(state: &State, f: &Folder, content: &[Content]) -> Value {
    let notes = content.contains(&Content::Notes);
    let photos = content.contains(&Content::Photos);
    let mut v = json!({
        "index": f.id,
        "path": f.path.display().to_string(),
        "added_ms": f.added_ms,
        "content": Content::list_json(content),
    });
    let path = state.index.db_path(&f.id);
    // Only an index that exists: a listing must not create one.
    let db = files::is_file(&path).then(|| db::Db::open(&path).ok()).flatten();
    if photos {
        v["photos"] = db.as_ref().map_or(Value::Null, photos::describe);
    }
    if let Some(db) = db.as_ref().filter(|_| notes)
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
    let never_scanned = (notes && v["scanned_at"].is_null()) || (photos && v["photos"]["scanned_at"].is_null());
    let pending = v["pending_files"].as_u64().unwrap_or(0) > 0
        || v["pending_chunks"].as_u64().unwrap_or(0) > 0
        || v["photos"]["pending"].as_u64().unwrap_or(0) > 0;
    let state_word = match &jobs.running {
        Some(r) if r.id == f.id => {
            v["sync"] = json!({ "phase": r.phase.as_str(), "done": r.done, "total": r.total });
            "syncing"
        }
        _ if jobs.queue.contains(&f.id) => "queued",
        _ if never_scanned => "new",
        _ if pending => "pending",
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
        "indexes": folders.iter().map(|f| describe(state, f, &f.content_for(&app))).collect::<Vec<_>>(),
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
    let content = f.content_for(&app);
    let mut v = describe(state, f, &content);
    v["on_ac_power"] = json!(state.index.power.on_ac());
    v["scheduled"] = json!(state.index.task.is_registered());
    v["embed_model"] = json!(embed::spec(cfg.runtime.embed.model).name);
    v["model_ready"] = json!(modules::check(state.embed.module, &cfg).is_ok());
    if content.contains(&Content::Photos) {
        v["photo_model"] = json!(photos::clip::NAME);
        v["photo_model_ready"] = json!(photos::model_ready(state, &cfg));
    }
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

/// `kind` of `index.add_folder` and `index.remove`: `notes` (the default) or `photos`.
fn content_param(p: &Params) -> Result<Option<Content>, RpcError> {
    match p.str("kind")? {
        None => Ok(None),
        Some(k) => Content::parse(k).map(Some).ok_or_else(|| {
            RpcError::invalid_params(tr!(
                "„kind“ ist „notes“ oder „photos“, nicht „{k}“.",
                "\"kind\" is \"notes\" or \"photos\", not \"{k}\".",
                k = k
            ))
        }),
    }
}

/// `index.add_folder`: approves a folder for the calling program, asking the user
/// first, and starts its first sync. Waits while the user decides.
pub fn add_folder(state: &Arc<State>, conn: &Arc<Conn>, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    check_enabled(&cfg)?;
    let p = Params::new(params);
    let content = content_param(&p)?.unwrap_or(Content::Notes);
    if content == Content::Photos {
        photos::check_enabled(&cfg)?;
    }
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
        .is_some_and(|f| f.allows(&app, content));
    let via = if already {
        None
    } else if consent::dev_auto_approve() {
        warn!(
            "{} ist gesetzt: {} ({}) für „{}“ ({}) ohne Rückfrage freigegeben",
            consent::ENV_DEV_AUTO_APPROVE,
            path.display(),
            content.as_str(),
            app.name,
            app.exe
        );
        Some(registry::VIA_DEV)
    } else {
        let outcome = state.index.consents.ask(
            &app,
            &path,
            content,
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
        let (folder, created) =
            reg.approve_content(&path, &app, via.unwrap_or(registry::VIA_CONSENT), sync::now_ms(), content);
        if via.is_some() {
            reg.save().map_err(internal)?;
            info!("{} ({}) für „{}“ ({}) freigegeben", path.display(), content.as_str(), app.name, app.exe);
        }
        (folder, created)
    };
    if let Err(e) = state.index.task.ensure() {
        warn!("Aufgabe für den Indexabgleich: {e}");
    }
    enqueue(state, std::slice::from_ref(&folder.id));
    let mut v = describe(state, &folder, &folder.content_for(&app));
    v["created"] = json!(created);
    v["approved"] = json!(if via.is_some() { "now" } else { "before" });
    Ok(v)
}

/// After approvals were taken back: a folder nobody uses loses its database, and
/// with the last folder the scheduled task goes. A folder still in use loses what
/// no program may read any more (its notes or its photos).
fn after_revoke(state: &State, id: &str, folder_removed: bool) {
    if !folder_removed {
        drop_unshared(state, id);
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

fn drop_unshared(state: &State, id: &str) {
    let Some(folder) = lock(&state.index.registry).by_id(id).cloned() else {
        return;
    };
    let path = state.index.db_path(id);
    if lock(&state.index.jobs).running.as_ref().is_some_and(|r| r.id == id) || !files::is_file(&path) {
        // The next sync drops it.
        return;
    }
    let Ok(db) = db::Db::open(&path) else {
        return;
    };
    let content = folder.content();
    let notes = !content.contains(&Content::Notes) && db.clear_notes().unwrap_or(false);
    let photos = !content.contains(&Content::Photos) && photos::store::clear(&db).unwrap_or(false);
    if notes || photos {
        info!("Index {id}: nicht mehr freigegebene Inhalte entfernt");
        state.index.bump(id);
    }
}

/// `index.remove`: the calling program gives up a folder.
pub fn remove(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let content = content_param(&p)?;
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
        let revoked = reg.revoke_content(&id, Some(&app), content).ok_or_else(not_approved)?;
        reg.save().map_err(internal)?;
        (id, revoked)
    };
    match content {
        Some(c) => info!("Index {id}: „{}“ gibt {} ab", app.name, c.as_str()),
        None => info!("Index {id}: „{}“ gibt den Ordner ab", app.name),
    }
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
    // The vision tower serves only the sync; queries use the text tower.
    if state.photos.vision.unload_unused() {
        info!("Bildmodell nach dem Abgleich entladen");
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
            .run(&embed::service_key(cfg), || embed::load(cfg), |e| {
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
            .run(&embed::service_key(cfg), || embed::load(cfg), |e| e.embed(doc_text).map(|(v, _)| v))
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
    let content = folder.content();
    let notes = content.contains(&Content::Notes);
    let with_photos = content.contains(&Content::Photos);
    let model_ready = notes && cfg.runtime.embed.enabled && modules::check(state.embed.module, &cfg).is_ok();
    let photo_model_ready = with_photos && photos::model_ready(state, &cfg);
    let mut model = ServiceModel { state, cfg: cfg.clone() };
    // Efficiency mode only while there is work for a model, and only if the user did
    // not ask for fast indexing; then this thread runs at normal priority as well, or
    // the model's other threads would wait for it.
    let working = (model_ready || photo_model_ready) && state.index.power.on_ac();
    let _eco = (working && crate::power::index_eco(&cfg)).then(|| state.index.eco.background());
    let _foreground = (working && !crate::power::index_eco(&cfg)).then(crate::power::ForegroundThread::begin);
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
    let result = if notes {
        sync::run(
            &mut db,
            &folder.path,
            model_ready.then_some(&mut model as &mut dyn sync::Model),
            hooks,
        )
        .map(Some)
    } else {
        if db.clear_notes().unwrap_or(false) {
            info!("Index {id}: Notizen entfernt (nicht mehr freigegeben)");
            state.index.bump(id);
        }
        Ok(None)
    };
    let photo_report = if with_photos && result.is_ok() {
        Some(sync_photos(state, id, &folder, &mut db, &cfg, photo_model_ready))
    } else {
        if photos::store::clear(&db).unwrap_or(false) {
            info!("Index {id}: Fotos entfernt (nicht mehr freigegeben)");
            state.index.bump(id);
        }
        None
    };
    let with_photo_report = |mut v: Value| {
        if let Some(p) = &photo_report {
            v["photos"] = p.clone();
        }
        v
    };
    match result {
        Ok(None) => finish(with_photo_report(json!({}))),
        Ok(Some(r)) => {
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
            finish(with_photo_report(r.to_json()));
        }
        Err(e) => {
            warn!("Index {id}: Abgleich fehlgeschlagen: {e}");
            finish(json!({ "error": "sync", "message": e }));
        }
    }
    state.index.bump(id);
}

/// The photo part of a sync: the vision tower for the photos, then, the first time,
/// the tag table (computed once with the text tower, ~1 min) for tagging the stored
/// vectors, so the search finds photos before their tags are there and the two
/// towers are never in memory together. Returns the report as JSON.
fn sync_photos(state: &Arc<State>, id: &str, folder: &Folder, db: &mut db::Db, cfg: &Config, ready: bool) -> Value {
    let started = Instant::now();
    let table = state.photos.cached_table();
    let mut model = photos::VisionModel { state, cfg: cfg.clone() };
    let mut last_note = Instant::now() - PROGRESS_EVERY;
    let mut last_phase = None;
    let mut progress = |phase: sync::Phase, done: usize, total: usize| {
        if let Some(r) = lock(&state.index.jobs).running.as_mut() {
            (r.phase, r.done, r.total) = (phase, done, total);
        }
        if last_phase != Some(phase) || last_note.elapsed() >= PROGRESS_EVERY || done == total {
            last_phase = Some(phase);
            last_note = Instant::now();
            notify(state, id, json!({ "index": id, "phase": phase.as_str(), "done": done, "total": total }));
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
    let result = photos::sync::run(
        db,
        &folder.path,
        ready.then_some(&mut model as &mut dyn photos::sync::Model),
        table.as_deref(),
        hooks,
    );
    let mut result = result;
    let cancelled = lock(&state.index.jobs).cancel.contains(id);
    if let Ok(r) = result.as_mut()
        && table.is_none()
        && ready
        && !cancelled
        && r.counts.embedded > 0
        && state.index.power.on_ac()
    {
        state.photos.vision.unload_unused();
        progress(sync::Phase::Tags, 0, 1);
        match state.photos.table(cfg) {
            Ok(t) => match photos::sync::retag(db, &t) {
                Ok(n) => {
                    r.retagged = n;
                    state.index.bump(id);
                }
                Err(e) => warn!("Index {id}: Schlagwörter: {e}"),
            },
            Err(e) => warn!("Index {id}: Schlagwörter nicht verfügbar: {e}"),
        }
        progress(sync::Phase::Tags, 1, 1);
    }
    match result {
        Ok(r) => {
            info!(
                "Index {id}: {} Fotos, {} neu, {} geändert, {} verschoben, {} entfernt, {} eingelesen, {} übersprungen, \
                 {} offen{} in {} ms",
                r.photos,
                r.added,
                r.changed,
                r.renamed,
                r.removed,
                r.embedded,
                r.counts.skipped_total(),
                r.counts.pending,
                r.stopped.map(|s| format!(" (gestoppt: {})", s.as_str())).unwrap_or_default(),
                started.elapsed().as_millis()
            );
            r.to_json()
        }
        Err(e) => {
            warn!("Index {id}: Fotoabgleich fehlgeschlagen: {e}");
            json!({ "error": "sync", "message": e })
        }
    }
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

/// `kind` of `index.search`: one kind or a list; notes if absent (what clients from
/// before photos expect).
fn kinds_param(params: &Map<String, Value>) -> Result<Vec<Content>, RpcError> {
    let bad = |k: &str| {
        RpcError::invalid_params(tr!(
            "„kind“ ist „note“ oder „photo“ (oder eine Liste davon), nicht „{k}“.",
            "\"kind\" is \"note\" or \"photo\" (or a list of them), not \"{k}\".",
            k = k
        ))
    };
    let one = |k: &str| match k {
        "note" => Ok(Content::Notes),
        "photo" => Ok(Content::Photos),
        other => Err(bad(other)),
    };
    let mut kinds = match params.get("kind") {
        None | Some(Value::Null) => vec![Content::Notes],
        Some(Value::String(k)) => vec![one(k)?],
        Some(Value::Array(list)) => list
            .iter()
            .map(|k| k.as_str().ok_or_else(|| bad(&k.to_string())).and_then(one))
            .collect::<Result<Vec<_>, _>>()?,
        Some(other) => return Err(bad(&other.to_string())),
    };
    kinds.sort();
    kinds.dedup();
    if kinds.is_empty() {
        return Err(bad("[]"));
    }
    Ok(kinds)
}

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
    let min_score = p.f32("min_score", -1.0..=1.0)?;
    let kinds = kinds_param(params)?;
    let (want_notes, want_photos) = (kinds.contains(&Content::Notes), kinds.contains(&Content::Photos));
    if want_photos {
        photos::check_enabled(&cfg)?;
    }
    let extra_prefix = p.str("path_prefix")?.map(|s| s.replace('\\', "/").trim_matches('/').to_lowercase());
    let app = conn.app();
    let targets = {
        let reg = lock(&state.index.registry);
        resolve_search(&reg, &app, &p)?
    };
    let _interactive = state.index.eco.interactive();
    let may = |f: &Folder, c: Content| kinds.contains(&c) && f.allows(&app, c);
    let notes_wanted = want_notes && targets.iter().any(|(f, _)| may(f, Content::Notes));
    let photos_wanted = want_photos && targets.iter().any(|(f, _)| may(f, Content::Photos));

    // The query vectors first: the models may need loading.
    let spec = embed::spec(cfg.runtime.embed.model);
    let started = Instant::now();
    let mut embed_ms = 0;
    let query_vec = if mode.needs_model() && notes_wanted {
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
        let run = state.embed.run(&embed::service_key(&cfg), || embed::load(&cfg), |e| {
            e.embed(&spec.query_text(&query)).map(|(v, _)| v)
        })?;
        embed_ms = started.elapsed().as_millis() as u64;
        Some(run.value)
    } else {
        None
    };
    let photo_started = Instant::now();
    let mut photo_embed_ms = 0;
    let photo_vec = if mode.needs_model() && photos_wanted {
        modules::check(state.photos.text.module, &cfg)?;
        let v = state.photos.embed_query(&cfg, &query)?;
        photo_embed_ms = photo_started.elapsed().as_millis() as u64;
        Some(v)
    } else {
        None
    };
    let model_id = spec.model_id();
    let searched = Instant::now();
    let mut notes_found: Vec<Value> = Vec::new();
    let mut photos_found: Vec<Value> = Vec::new();
    let mut indexes: Vec<Value> = Vec::new();
    for (folder, folder_prefix) in &targets {
        let path = state.index.db_path(&folder.id);
        let content: Vec<Content> = kinds.iter().copied().filter(|c| folder.allows(&app, *c)).collect();
        if content.is_empty() {
            continue;
        }
        if !files::is_file(&path) {
            indexes.push(json!({
                "index": folder.id,
                "path": folder.path.display().to_string(),
                "content": Content::list_json(&content),
                "state": "new",
            }));
            continue;
        }
        let db = db::Db::open(&path).map_err(internal)?;
        let prefix = match (folder_prefix, &extra_prefix) {
            (Some(a), Some(b)) if !b.is_empty() => Some(format!("{a}/{b}")),
            (Some(a), _) => Some(a.clone()),
            (None, Some(b)) if !b.is_empty() => Some(b.clone()),
            _ => None,
        };
        let mut info = json!({
            "index": folder.id,
            "path": folder.path.display().to_string(),
            "content": Content::list_json(&content),
        });
        if content.contains(&Content::Notes) {
            let filter = search::Filter {
                path_prefix: prefix.clone(),
                kind: Some("note".to_string()),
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
            let mut ranked = match mode {
                Mode::Semantic => dense,
                Mode::Keyword => search::keyword(&db, &query, allowed.as_ref(), cand).map_err(internal)?,
                Mode::Hybrid => {
                    let lexical = search::keyword(&db, &query, allowed.as_ref(), cand).map_err(internal)?;
                    search::fuse(&dense, &lexical)
                }
            };
            if mode == Mode::Semantic
                && let Some(min) = min_score
            {
                ranked.retain(|(_, s)| *s >= min);
            }
            let hits = search::hits(&db, &ranked, &query, per_note, k).map_err(internal)?;
            let synced_at = db.meta_i64(db::key::SYNCED_AT);
            let counts = db.counts().map_err(internal)?;
            info["synced_at"] = json!(synced_at);
            info["scanned_at"] = json!(db.meta_i64(db::key::SCANNED_AT));
            info["pending_files"] = json!(db.meta_i64(db::key::PENDING_FILES).unwrap_or(0));
            info["pending_chunks"] = json!(counts.chunks - counts.embedded);
            // A note deleted since the last sync is not offered.
            let grant = files::grant_index_folder(&folder.path).ok();
            for h in hits {
                let abs = folder.path.join(h.rel.replace('/', "\\"));
                if grant.is_some() && files::metadata(&abs).is_err() {
                    continue;
                }
                notes_found.push(json!({
                    "kind": "note",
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
        if content.contains(&Content::Photos) {
            let q = photos::Query {
                text: &query,
                vector: photo_vec.as_deref(),
                mode,
                k,
                min_score,
            };
            photos_found.extend(photos::search_folder(state, folder, &db, prefix.as_deref(), &q).map_err(internal)?);
            info["photos"] = photos::describe(&db);
        }
        indexes.push(info);
    }
    photos::sort_by_score(&mut notes_found);
    notes_found.truncate(k);
    photos::sort_by_score(&mut photos_found);
    photos_found.truncate(k);
    // Scores of different kinds come from different models: each kind is ranked on
    // its own, notes first.
    let mut results = notes_found;
    results.extend(photos_found);
    state.changed();
    let mut out = json!({
        "query": query,
        "mode": mode.as_str(),
        "kinds": kinds.iter().map(|c| if *c == Content::Notes { "note" } else { "photo" }).collect::<Vec<_>>(),
        "model": if mode.needs_model() && notes_wanted { Some(spec.name) } else { None },
        "results": results,
        "indexes": indexes,
        "timing_ms": { "embed": embed_ms, "search": searched.elapsed().as_millis() as u64 },
    });
    if want_photos {
        out["photo_model"] = json!(if mode.needs_model() && photos_wanted { Some(photos::clip::NAME) } else { None });
        out["timing_ms"]["embed_photo"] = json!(photo_embed_ms);
    }
    Ok(out)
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
            let mut v = describe(state, f, &f.content());
            v["apps"] = json!(f.apps.iter().map(|a| json!({
                "name": a.app.name,
                "exe": a.app.exe,
                "dir": a.app.dir(),
                "approved_ms": a.approved_ms,
                "via": a.via,
                "content": Content::list_json(&a.content),
            })).collect::<Vec<_>>());
            v
        }).collect::<Vec<_>>(),
    }))
}

/// `runtime.approvals.revoke`: takes back one program's approval of a folder, or all;
/// only for notes or photos with `kind`.
pub fn approvals_revoke(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    require_manager(conn)?;
    let p = Params::new(params);
    let content = content_param(&p)?;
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
        let r = reg.revoke_content(id, app.as_ref(), content).ok_or_else(|| {
            RpcError::new(code::NOT_FOUND, tr!("Diesen Index gibt es nicht.", "No such index."))
        })?;
        reg.save().map_err(internal)?;
        r
    };
    info!("Verwaltung: {} Freigabe(n) von Index {id} entzogen", revoked.approvals);
    after_revoke(state, id, revoked.folder_removed);
    Ok(json!({ "index": id, "revoked": revoked.approvals, "index_deleted": revoked.folder_removed }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::files::TestDir;

    #[test]
    fn a_folder_search_reaches_shared_folders_around_and_inside_it() {
        let dir = TestDir::new("index-resolve");
        let docs = dir.join("Dokumente");
        let photos = docs.join("Bilder");
        let other = dir.join("Anderes");
        for d in [&photos, &other] {
            files::create_dirs(d).unwrap();
        }
        let app = App {
            name: "Emberwick".into(),
            exe: r"C:\Programme\Emberwick\emberwick.exe".into(),
        };
        let mut reg = Registry::load(dir.path());
        reg.approve_content(&docs, &app, registry::VIA_CONSENT, 1, Content::Notes);
        reg.approve_content(&photos, &app, registry::VIA_CONSENT, 1, Content::Photos);
        let params = |folder: &Path| json!({ "folder": folder }).as_object().unwrap().clone();
        let search = |folder: &Path| {
            let map = params(folder);
            resolve_search(&reg, &app, &Params::new(&map))
                .map(|t| t.into_iter().map(|(f, prefix)| (f.path, prefix)).collect::<Vec<_>>())
        };
        // Inside the photo folder: both folders around it, each below the path only.
        let trip = photos.join("Urlaub");
        assert_eq!(
            search(&trip).unwrap(),
            [
                (docs.clone(), Some("bilder/urlaub".to_string())),
                (photos.clone(), Some("urlaub".to_string()))
            ]
        );
        // The notes folder: all of it, and the photo folder inside it.
        assert_eq!(search(&docs).unwrap(), [(docs.clone(), None), (photos.clone(), None)]);
        // Their parent holds both; a folder beside them reaches none.
        assert_eq!(search(dir.path()).unwrap().len(), 2);
        assert_eq!(search(&other).unwrap_err().code, code::NOT_APPROVED);
        // Everything else still names exactly one folder.
        let map = params(&trip);
        assert_eq!(resolve(&reg, &app, &Params::new(&map)).unwrap().len(), 1);
    }
}
