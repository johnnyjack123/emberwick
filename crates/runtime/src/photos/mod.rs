//! The `photos` module: photos in shared folders found by what they show
//! (SigLIP 2), tagged from a fixed vocabulary, and similar photos.
//!
//! Photos are part of the index rather than a store of their own: the same shared
//! folders (an approval names notes, photos or both), the same consent, one database
//! per folder, the same sync job and scheduled task, and `index.search` with
//! `kind: "photo"`. What differs is kept apart: the photo rows and their vectors
//! live in tables of their own, because SigLIP's vectors are in another space than
//! the notes' embeddings and cannot be ranked against them. This module owns the
//! model (vision tower for indexing, text tower for queries, loaded separately) and
//! the photo-only methods `photos.similar` and `photos.tags`.

pub mod clip;
pub mod decode;
pub mod store;
pub mod sync;
pub mod tags;

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use emberwick_core::config::Config;
use emberwick_core::{files, info, tr, warn};
use emberwick_models::modules::Module;
use emberwick_runtime_client::protocol::code;

use crate::index::db::{self, Db};
use crate::index::registry::{Content, Folder};
use crate::index::search::{self, Mode, Vectors};
use crate::rpc::{Params, RpcError};
use crate::server::Conn;
use crate::service::Service;
use crate::{State, modules};

/// Key of the loaded towers: one model, loaded again only for another number of threads.
fn key(cfg: &Config) -> String {
    format!("siglip2#{}", crate::power::index_threads(cfg))
}

pub struct Photos {
    pub vision: Service<clip::Vision>,
    pub text: Service<clip::Text>,
    table: Mutex<Option<Arc<tags::Table>>>,
}

impl Photos {
    pub fn new(module: &'static Module, idle: Duration) -> Self {
        Self {
            vision: Service::new(module, idle),
            text: Service::new(module, idle),
            table: Mutex::new(None),
        }
    }

    pub fn set_idle_unload(&self, idle: Duration) {
        self.vision.set_idle_unload(idle);
        self.text.set_idle_unload(idle);
    }

    pub fn active(&self) -> bool {
        self.vision.active() || self.text.active()
    }

    /// The tag table if it is in memory or cached on disk; never computes it.
    pub fn cached_table(&self) -> Option<Arc<tags::Table>> {
        let mut slot = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = tags::Table::load_cached(&modules_dir()).map(Arc::new);
        }
        slot.clone()
    }

    /// The tag table: from memory, from the cache, or computed once with the text
    /// tower (~1 min on two threads; the tower is unloaded again right after).
    pub fn table(&self, cfg: &Config) -> Result<Arc<tags::Table>, String> {
        if let Some(t) = self.cached_table() {
            return Ok(t);
        }
        let mut slot = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(t) = slot.as_ref() {
            return Ok(t.clone());
        }
        let modules_dir = modules_dir();
        let started = Instant::now();
        let loaded_before = self.text.snapshot().state == crate::service::State::Loaded;
        let table = self
            .text
            .run(&key(cfg), || clip::load_text(cfg), |t| tags::Table::compute(t).map_err(RpcError::failed))
            .map(|r| r.value)
            .map_err(|e| e.message)?;
        if !loaded_before {
            self.text.unload_unused();
        }
        info!(
            "Schlagwörter: {} Vektoren in {} ms berechnet",
            table.words.len(),
            started.elapsed().as_millis()
        );
        if let Err(e) = table.save_cache(&modules_dir) {
            warn!("Schlagwörter lassen sich nicht zwischenspeichern: {e}");
        }
        let t = Arc::new(table);
        *slot = Some(t.clone());
        Ok(t)
    }

    /// The query as a vector of the text tower.
    pub fn embed_query(&self, cfg: &Config, query: &str) -> Result<Vec<f32>, RpcError> {
        Ok(self
            .text
            .run(&key(cfg), || clip::load_text(cfg), |t| t.embed_one(query).map_err(RpcError::failed))?
            .value)
    }
}

fn modules_dir() -> std::path::PathBuf {
    emberwick_core::paths::data_dir().join(emberwick_core::paths::MODULES)
}

/// The vision tower behind the service, for the sync.
pub struct VisionModel<'a> {
    pub state: &'a State,
    pub cfg: Config,
}

impl sync::Model for VisionModel<'_> {
    fn id(&self) -> String {
        clip::model_id()
    }

    fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String> {
        let cfg = &self.cfg;
        self.state
            .photos
            .vision
            .run(&key(cfg), || clip::load_vision(cfg), |v| v.embed(chw).map_err(RpcError::failed))
            .map(|r| r.value)
            .map_err(|e| e.message)
    }

    fn decoders(&self) -> usize {
        decoders(&self.cfg)
    }
}

/// Photos decoded at once with these settings. At most [`MAX_DECODERS`]: a large photo
/// takes up to ~50 MB while it is decoded (12 MP HEIC).
pub fn decoders(cfg: &Config) -> usize {
    crate::power::index_workers(cfg).min(MAX_DECODERS)
}

const MAX_DECODERS: usize = 4;

/// Whether the photos can be embedded now (module on, model complete).
pub fn model_ready(state: &State, cfg: &Config) -> bool {
    cfg.runtime.photos.enabled && modules::check(state.photos.vision.module, cfg).is_ok()
}

pub fn check_enabled(cfg: &Config) -> Result<(), RpcError> {
    if cfg.runtime.photos.enabled {
        return Ok(());
    }
    Err(RpcError::new(
        code::MODULE_DISABLED,
        tr!(
            "Das Modul „Fotosuche“ ist in den Einstellungen abgeschaltet (Lokale KI-Laufzeit).",
            "The module \"Photo search\" is turned off in the settings (Local AI runtime)."
        ),
    )
    .with_data(json!({ "module": "photos" })))
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

/// The photo part of a folder's status.
pub fn describe(db: &Db) -> Value {
    let Ok(c) = store::counts(db) else {
        return Value::Null;
    };
    json!({
        "photos": c.photos,
        "embedded": c.embedded,
        "pending": c.pending,
        "skipped": c.skipped_json(),
        "model": db.meta(db::key::PHOTO_MODEL).ok().flatten(),
        "synced_at": db.meta_i64(db::key::PHOTOS_SYNCED_AT),
        "scanned_at": db.meta_i64(db::key::PHOTOS_SCANNED_AT),
    })
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

/// The shown tags of a stored tag list, in both languages.
fn shown_tags(stored: &str, all: bool) -> Vec<Value> {
    tags::decode(stored)
        .into_iter()
        .filter(|(_, score)| all || *score >= tags::SHOW)
        .filter_map(|(id, score)| {
            let w = tags::word(&id)?;
            let mut v = json!({ "id": id, "de": w.de, "en": w.en, "score": score });
            if all {
                v["shown"] = json!(score >= tags::SHOW);
            }
            Some(v)
        })
        .collect()
}

pub fn photo_json(folder: &Folder, p: &store::Photo, score: Option<f32>) -> Value {
    let abs = folder.path.join(p.rel.replace('/', "\\"));
    let title = p.rel.rsplit('/').next().unwrap_or(&p.rel).to_string();
    let mut v = json!({
        "kind": "photo",
        "path": abs.display().to_string(),
        "relative_path": p.rel,
        "title": title,
        "index": folder.id,
        "modified_ms": p.mtime,
        "bytes": p.size,
        "taken": p.taken,
        "width": p.width,
        "height": p.height,
        "tags": shown_tags(&p.tags, false),
    });
    if let Some(s) = score {
        v["score"] = json!(s);
    }
    if !p.camera.is_empty() {
        v["camera"] = json!(p.camera);
    }
    v
}

/// What a photo search needs per call.
pub struct Query<'a> {
    pub text: &'a str,
    pub vector: Option<&'a [f32]>,
    pub mode: Mode,
    pub k: usize,
    pub min_score: Option<f32>,
}

/// The best photos of one folder's index.
pub fn search_folder(
    state: &State,
    folder: &Folder,
    db: &Db,
    prefix: Option<&str>,
    q: &Query<'_>,
) -> Result<Vec<Value>, String> {
    let allowed = store::allowed(db, prefix)?;
    let cand = (q.k * 4).max(50);
    let dense = match q.vector {
        Some(v) => vectors_for(state, &folder.id, db)?.top(v, allowed.as_ref(), cand),
        None => Vec::new(),
    };
    let mut ranked = match q.mode {
        Mode::Semantic => dense,
        Mode::Keyword => store::keyword(db, q.text, allowed.as_ref(), cand)?,
        Mode::Hybrid => search::fuse(&dense, &store::keyword(db, q.text, allowed.as_ref(), cand)?),
    };
    if q.mode == Mode::Semantic
        && let Some(min) = q.min_score
    {
        ranked.retain(|(_, s)| *s >= min);
    }
    // A photo deleted since the last sync is not offered.
    let grant = files::grant_index_folder(&folder.path).ok();
    let mut out = Vec::new();
    for (id, score) in ranked {
        let Some(p) = store::by_id(db, id)? else {
            continue;
        };
        if grant.is_some() && files::metadata(folder.path.join(p.rel.replace('/', "\\"))).is_err() {
            continue;
        }
        out.push(photo_json(folder, &p, Some(score)));
        if out.len() >= q.k {
            break;
        }
    }
    Ok(out)
}

/// The photo vectors of an index from memory, loaded again after a sync changed them.
fn vectors_for(state: &State, id: &str, db: &Db) -> Result<Arc<Vectors>, String> {
    let generation = state.index.generation(id);
    let key = format!("{id}#photos");
    let model = clip::model_id();
    let run = state
        .index
        .vectors
        .run(
            "vectors",
            || Ok(crate::index::Cache::new()),
            |cache| {
                if let Some((g, v)) = cache.get(&key)
                    && *g == generation
                    && v.model == model
                {
                    return Ok(v.clone());
                }
                let v = Arc::new(Vectors::load_photos(db, &model, clip::DIM).map_err(RpcError::failed)?);
                cache.insert(key.clone(), (generation, v.clone()));
                Ok(v)
            },
        )
        .map_err(|e| e.message)?;
    Ok(run.value)
}

// ---------------------------------------------------------------------------
// photos.similar, photos.tags
// ---------------------------------------------------------------------------

/// The approved photo folder holding `path`, its database, and the photo's row.
fn locate(state: &State, conn: &Conn, path: &Path) -> Result<(Folder, Db, store::Photo), RpcError> {
    let app = conn.app();
    let folder = {
        let reg = state.index.registry.lock().unwrap_or_else(PoisonError::into_inner);
        reg.for_app(&app)
            .into_iter()
            .filter(|f| f.allows(&app, Content::Photos))
            .find(|f| crate::index::registry::is_within(path, &f.path))
            .cloned()
    }
    .ok_or_else(crate::index::not_approved)?;
    let rel = crate::index::relative(path, &folder.path).unwrap_or_default();
    let db_path = state.index.db_path(&folder.id);
    let not_indexed = || {
        RpcError::new(
            code::NOT_FOUND,
            tr!(
                "{path} ist (noch) nicht im Index.",
                "{path} isn't in the index (yet).",
                path = path.display()
            ),
        )
    };
    if !files::is_file(&db_path) {
        return Err(not_indexed());
    }
    let db = Db::open(&db_path).map_err(RpcError::failed)?;
    let photo = store::by_path(&db, &rel).map_err(RpcError::failed)?.ok_or_else(not_indexed)?;
    Ok((folder, db, photo))
}

fn path_param(p: &Params) -> Result<std::path::PathBuf, RpcError> {
    crate::absolute_path(p.str("path")?.unwrap_or_default(), "path")
}

/// `photos.tags`: tags (all stored, with `shown`) and metadata of one photo.
pub fn tags_request(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    crate::index::check_enabled(&cfg)?;
    check_enabled(&cfg)?;
    let p = Params::new(params);
    let path = path_param(&p)?;
    let (folder, _db, photo) = locate(state, conn, &path)?;
    let mut v = photo_json(&folder, &photo, None);
    v["tags"] = json!(shown_tags(&photo.tags, true));
    v["state"] = json!(match (&photo.skip, photo.embedded) {
        (Some(_), _) => "skipped",
        (None, true) => "ready",
        (None, false) => "pending",
    });
    if let Some(s) = &photo.skip {
        v["skip"] = json!(s);
    }
    Ok(v)
}

/// `photos.similar`: the photos most like one in the index, from every photo folder
/// shared with the program.
pub fn similar_request(state: &State, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let cfg = state.reload_config();
    crate::index::check_enabled(&cfg)?;
    check_enabled(&cfg)?;
    let p = Params::new(params);
    let path = path_param(&p)?;
    let k = p.u32("k", 1..=100)?.unwrap_or(20) as usize;
    let started = Instant::now();
    let (source_folder, db, photo) = locate(state, conn, &path)?;
    let vector = store::vector_of(&db, photo.id, clip::DIM)
        .map_err(RpcError::failed)?
        .ok_or_else(|| {
            RpcError::new(
                code::NOT_FOUND,
                tr!(
                    "{path} ist noch nicht eingelesen.",
                    "{path} hasn't been read yet.",
                    path = path.display()
                ),
            )
            .with_data(json!({ "state": if photo.skip.is_some() { "skipped" } else { "pending" } }))
        })?;
    drop(db);
    let app = conn.app();
    let folders: Vec<Folder> = {
        let reg = state.index.registry.lock().unwrap_or_else(PoisonError::into_inner);
        reg.for_app(&app).into_iter().filter(|f| f.allows(&app, Content::Photos)).cloned().collect()
    };
    let _interactive = state.index.eco.interactive();
    let q = Query {
        text: "",
        vector: Some(&vector),
        mode: Mode::Semantic,
        // One more: the photo itself comes first.
        k: k + 1,
        min_score: None,
    };
    let mut results = Vec::new();
    for f in &folders {
        let path = state.index.db_path(&f.id);
        if !files::is_file(&path) {
            continue;
        }
        let db = Db::open(&path).map_err(RpcError::failed)?;
        let found = search_folder(state, f, &db, None, &q).map_err(RpcError::failed)?;
        results.extend(found.into_iter().filter(|r| {
            !(f.id == source_folder.id && r["relative_path"].as_str() == Some(photo.rel.as_str()))
        }));
    }
    sort_by_score(&mut results);
    results.truncate(k);
    state.changed();
    Ok(json!({
        "path": path.display().to_string(),
        "results": results,
        "timing_ms": { "search": started.elapsed().as_millis() as u64 },
    }))
}

pub fn sort_by_score(results: &mut [Value]) {
    results.sort_by(|a, b| {
        let (x, y) = (a["score"].as_f64().unwrap_or(0.0), b["score"].as_f64().unwrap_or(0.0));
        y.total_cmp(&x)
    });
}

// ---------------------------------------------------------------------------
// runtime.hello, runtime.status
// ---------------------------------------------------------------------------

impl Photos {
    /// One state for both towers: loaded or loading if either is.
    fn state_word(&self, cfg: &Config) -> Value {
        let vision = self.vision.snapshot().state;
        let word = modules::state(&self.text, &modules::check(self.text.module, cfg));
        match vision {
            crate::service::State::Idle => json!(word),
            _ if word == "loaded" || word == "loading" => json!(word),
            other => json!(other.as_str()),
        }
    }

    pub fn summary(&self, cfg: &Config) -> Value {
        let mut v = modules::summary(&self.text, cfg);
        v["state"] = self.state_word(cfg);
        v
    }

    pub fn status(&self, cfg: &Config) -> Value {
        let mut v = modules::status(&self.text, cfg, clip::NAME);
        let (vision, text) = (self.vision.snapshot(), self.text.snapshot());
        v["state"] = self.state_word(cfg);
        v["loaded"] = json!(
            vision.state == crate::service::State::Loaded || text.state == crate::service::State::Loaded
        );
        v["active_requests"] = json!(vision.requests + text.requests);
        v["towers"] = json!({
            "vision": { "state": vision.state.as_str(), "last_load_ms": vision.load_ms },
            "text": { "state": text.state.as_str(), "last_load_ms": text.load_ms },
        });
        v
    }
}
