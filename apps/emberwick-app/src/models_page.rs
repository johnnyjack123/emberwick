//! Modelle page: status of the local models, verification and downloads.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emberwick_core::config::Config;
use emberwick_core::tr;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::models::{self, PACKAGES, Package, State, human_size};
use crate::ui::{self, Severity};
use crate::{AppWindow, ModelPackage, ModelsState};

// Row states shared with ui/models.slint.
const COMPLETE: i32 = 0;
const MISSING: i32 = 1;
const INCOMPLETE: i32 = 2;
const DOWNLOADING: i32 = 3;
const VERIFYING: i32 = 4;
const FAILED: i32 = 5;

struct Ctl {
    rows: Rc<VecModel<ModelPackage>>,
    config: Config,
    /// Running jobs by package id.
    jobs: HashMap<&'static str, Arc<AtomicBool>>,
    /// Files that failed verification, re-fetched by the next download.
    bad: HashMap<&'static str, Vec<String>>,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

pub fn init(ui: &AppWindow, config: &Config) {
    let rows = Rc::new(VecModel::<ModelPackage>::default());
    let state = ui.global::<ModelsState>();
    state.set_packages(ModelRc::from(rows.clone()));
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            rows,
            config: config.clone(),
            jobs: HashMap::new(),
            bad: HashMap::new(),
        })
    });

    let w = ui.as_weak();
    state.on_rescan(move || rescan(&w.unwrap()));
    let w = ui.as_weak();
    state.on_download(move |id| download(&w.unwrap(), &id));
    state.on_cancel(|id| {
        with(|c| {
            if let Some(flag) = c.jobs.get(id.as_str()) {
                flag.store(true, Ordering::Relaxed);
            }
        });
    });
    let w = ui.as_weak();
    state.on_verify(move |id| verify(&w.unwrap(), &id));
    let w = ui.as_weak();
    state.on_open_folder(move |id| {
        let dir = emberwick_core::paths::models_dir();
        let target = Package::by_id(&id)
            .map(|p| dir.join(p.folder.replace('/', "\\")))
            .filter(|p| emberwick_core::files::is_dir(p))
            .unwrap_or(dir);
        if !emberwick_core::files::is_dir(&target) || !crate::win::open_in_explorer(&target) {
            ui::toast(
                &w.unwrap(),
                tr!(
                    "Der Ordner existiert noch nicht.",
                    "The folder doesn't exist yet."
                ),
                Severity::Info,
            );
        }
    });
    let w = ui.as_weak();
    state.on_open_source(move |id| {
        if let Some(p) = Package::by_id(&id) {
            open_link(&w.unwrap(), p.source_url);
        }
    });
    let w = ui.as_weak();
    state.on_open_terms(move |id| {
        if let Some(t) = Package::by_id(&id).and_then(|p| p.terms.as_ref()) {
            open_link(&w.unwrap(), t.url);
        }
    });
}

fn open_link(ui: &AppWindow, url: &str) {
    if !emberwick_ui::clipboard::open_url(url) {
        ui::toast(
            ui,
            tr!(
                "Der Link kann nicht geöffnet werden.",
                "Can't open the link."
            ),
            Severity::Warning,
        );
    }
}

/// The page became visible (or the user asked): read the folder again.
pub fn rescan(ui: &AppWindow) {
    let dir = emberwick_core::paths::models_dir();
    let state = ui.global::<ModelsState>();
    state.set_models_dir(dir.display().to_string().into());
    with(|c| {
        let rows: Vec<ModelPackage> = PACKAGES
            .iter()
            .enumerate()
            .map(|(i, p)| {
                // A running job owns its row until it finishes.
                if c.jobs.contains_key(p.id)
                    && let Some(row) = c.rows.row_data(i)
                {
                    return row;
                }
                status_row(p, &dir, &c.config, c.bad.get(p.id))
            })
            .collect();
        emberwick_fluent::rows::update_eq(&c.rows, rows);
    });
    let extra = models::extra_files(&dir);
    state.set_extra(if extra.is_empty() {
        SharedString::new()
    } else {
        let mut lines: Vec<String> = extra
            .iter()
            .take(12)
            .map(|(rel, size)| format!("{rel}  ({})", human_size(*size)))
            .collect();
        if extra.len() > 12 {
            lines.push(tr!(
                "… und {n} weitere",
                "… and {n} more",
                n = extra.len() - 12
            ));
        }
        lines.join("\n").into()
    });
    state.set_disk(
        models::free_disk_space(&dir)
            .map(|free| {
                tr!(
                    "Freier Speicher auf diesem Laufwerk: {free}",
                    "Free space on this drive: {free}",
                    free = human_size(free)
                )
            })
            .unwrap_or_default()
            .into(),
    );
}

fn status_row(
    p: &Package,
    dir: &std::path::Path,
    config: &Config,
    bad: Option<&Vec<String>>,
) -> ModelPackage {
    let scan = p.scan(dir);
    let (state, status) = match (scan.state, bad) {
        (_, Some(bad)) if !bad.is_empty() => (
            FAILED,
            tr!(
                "Beschädigt: {files}. „Ergänzen“ lädt die Dateien neu.",
                "Damaged: {files}. \"Repair\" downloads them again.",
                files = bad.join(", ")
            ),
        ),
        (State::Complete, _) => (
            COMPLETE,
            tr!(
                "Vorhanden · {size}",
                "Installed · {size}",
                size = human_size(scan.present)
            ),
        ),
        (State::Missing, _) => (MISSING, tr!("Nicht vorhanden", "Not installed").to_string()),
        (State::Incomplete, _) => (
            INCOMPLETE,
            tr!(
                "Unvollständig: {problems}",
                "Incomplete: {problems}",
                problems = scan.problems.join(", ")
            ),
        ),
    };
    ModelPackage {
        id: p.id.into(),
        name: p.name.get().into(),
        purpose: p.purpose.get().into(),
        glyph: p.glyph.into(),
        size: human_size(p.total_size()).into(),
        state,
        status: status.into(),
        location: dir
            .join(p.folder.replace('/', "\\"))
            .display()
            .to_string()
            .into(),
        files: p.file_list(dir).into(),
        source: p.source.get().into(),
        license: p.license.into(),
        terms: p.terms.as_ref().map(|t| t.note.get()).unwrap_or_default().into(),
        progress: 0.0,
        in_use: (p.in_use)(config),
    }
}

fn set_row(id: &str, update: impl FnOnce(&mut ModelPackage)) {
    with(|c| {
        for i in 0..c.rows.row_count() {
            if let Some(mut row) = c.rows.row_data(i)
                && row.id == id
            {
                update(&mut row);
                c.rows.set_row_data(i, row);
                return;
            }
        }
    });
}

/// Starts a job unless one runs for this package. Returns its cancel flag.
fn start_job(id: &'static str) -> Option<Arc<AtomicBool>> {
    with(|c| {
        if c.jobs.contains_key(id) {
            return None;
        }
        let flag = Arc::new(AtomicBool::new(false));
        c.jobs.insert(id, flag.clone());
        Some(flag)
    })
    .flatten()
}

fn end_job(id: &str) {
    with(|c| c.jobs.remove(id));
}

/// Sends progress to the UI at most ten times a second.
struct Throttle {
    last: Option<Instant>,
}

impl Throttle {
    fn due(&mut self) -> bool {
        let now = Instant::now();
        if self
            .last
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(100))
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

fn download(ui: &AppWindow, id: &str) {
    let Some(pkg) = Package::by_id(id) else {
        return;
    };
    let Some(cancel) = start_job(pkg.id) else {
        return;
    };
    let force = with(|c| c.bad.get(pkg.id).cloned().unwrap_or_default()).unwrap_or_default();
    set_row(pkg.id, |r| {
        r.state = DOWNLOADING;
        r.progress = 0.0;
        r.status = tr!("Verbindung wird aufgebaut …", "Connecting…").into();
    });
    emberwick_core::info!("Download gestartet: {}", pkg.id);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let dir = emberwick_core::paths::models_dir();
        let mut throttle = Throttle { last: None };
        let progress_weak = weak.clone();
        let result = models::download(pkg, &dir, &force, &cancel, &mut |done, total| {
            if !throttle.due() {
                return;
            }
            let text = tr!(
                "{done} von {total}",
                "{done} of {total}",
                done = human_size(done),
                total = human_size(total)
            );
            let fraction = if total > 0 {
                done as f32 / total as f32
            } else {
                0.0
            };
            let _ = progress_weak.upgrade_in_event_loop(move |_| {
                set_row(pkg.id, |r| {
                    r.progress = fraction;
                    r.status = text.into();
                });
            });
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(pkg.id);
            match result {
                Ok(()) => {
                    with(|c| c.bad.remove(pkg.id));
                    rescan(&ui);
                    ui::toast(
                        &ui,
                        &tr!("{name} ist bereit.", "{name} is ready.", name = pkg.name),
                        Severity::Success,
                    );
                }
                Err(e) if models::download::is_cancelled(&e) => {
                    rescan(&ui);
                    ui::toast(
                        &ui,
                        tr!("Download abgebrochen.", "Download cancelled."),
                        Severity::Info,
                    );
                }
                Err(e) => {
                    emberwick_core::warn!("Download {} fehlgeschlagen: {e}", pkg.id);
                    rescan(&ui);
                    set_row(pkg.id, |r| {
                        r.state = FAILED;
                        r.status = e.into();
                    });
                }
            }
        });
    });
}

fn verify(ui: &AppWindow, id: &str) {
    let Some(pkg) = Package::by_id(id) else {
        return;
    };
    let Some(cancel) = start_job(pkg.id) else {
        return;
    };
    set_row(pkg.id, |r| {
        r.state = VERIFYING;
        r.progress = 0.0;
        r.status = tr!("Prüfsummen werden berechnet …", "Calculating checksums…").into();
    });
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let dir = emberwick_core::paths::models_dir();
        let mut throttle = Throttle { last: None };
        let progress_weak = weak.clone();
        let result = models::verify(pkg, &dir, &cancel, &mut |done, total| {
            if !throttle.due() {
                return;
            }
            let fraction = if total > 0 {
                done as f32 / total as f32
            } else {
                0.0
            };
            let _ = progress_weak.upgrade_in_event_loop(move |_| {
                set_row(pkg.id, |r| r.progress = fraction);
            });
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(pkg.id);
            match result {
                Ok(bad) if bad.is_empty() => {
                    with(|c| c.bad.remove(pkg.id));
                    rescan(&ui);
                    set_row(pkg.id, |r| {
                        if r.state == COMPLETE {
                            r.status = tr!(
                                "{s} · Prüfsummen stimmen",
                                "{s} · Checksums match",
                                s = r.status
                            )
                            .into();
                        }
                    });
                }
                Ok(bad) => {
                    emberwick_core::warn!("Modell {} beschädigt: {}", pkg.id, bad.join(", "));
                    with(|c| c.bad.insert(pkg.id, bad));
                    rescan(&ui);
                }
                Err(e) => {
                    rescan(&ui);
                    if !models::download::is_cancelled(&e) {
                        ui::toast(
                            &ui,
                            &tr!("Prüfen fehlgeschlagen: {e}", "Check failed: {e}", e = e),
                            Severity::Warning,
                        );
                    }
                }
            }
        });
    });
}

/// Whether a download or check still runs, to warn before closing.
pub fn busy() -> bool {
    with(|c| !c.jobs.is_empty()).unwrap_or(false)
}
