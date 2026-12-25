//! Models: status of the local models, grouped by feature, verification and
//! downloads. The Modelle tab shows every group, each feature tab its own.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emberwick_core::config::{Config, EmbedModelKind, SpeechEngineKind};
use emberwick_core::i18n::Text;
use emberwick_core::tr;
use emberwick_speech::engine::{EngineKind, effective_config};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::models::need::{self, Tone};
use crate::models::{self, Package, State, human_size};
use crate::ui::{self, Severity};
use crate::{AppWindow, ModelGroup, ModelPackage, ModelsState};

/// The models of one feature.
struct Group {
    id: &'static str,
    title: Text,
    help: Text,
    /// Instead of cards, for a feature without downloads.
    note: Text,
    packages: &'static [&'static str],
}

const NO_TEXT: Text = Text::new("", "");

/// Fixed order: the feature tabs show theirs by index (`ModelsState.groups[i]` in
/// ui/features.slint, ui/search.slint and ui/wakeword.slint).
const GROUPS: [Group; 6] = [
    Group {
        id: "ocr",
        title: Text::new("Texterkennung", "Text recognition"),
        help: Text::new(
            "Erkennt Text auf dem Bildschirm, für die Bildschirmsuche.",
            "Recognizes text on the screen, for screen search.",
        ),
        note: NO_TEXT,
        packages: &["ocr"],
    },
    Group {
        id: "speech",
        title: Text::new("Spracherkennung", "Speech recognition"),
        help: Text::new(
            "Silero VAD erkennt, wann du sprichst; dazu kommt eines der beiden Erkennungsmodelle. Sie sind Varianten für dieselbe Aufgabe, verwendet wird nur das gewählte.",
            "Silero VAD detects when you speak, plus one of the two recognition models. They are variants for the same task; only the chosen one is used.",
        ),
        note: NO_TEXT,
        packages: &["vad", "parakeet", "whisper"],
    },
    Group {
        id: "tts",
        title: Text::new("Sprachausgabe", "Speech output"),
        help: Text::new(
            "Eigene Stimmen, die auf diesem Gerät laufen: ein Paket je Sprache und der Audio-Decoder, den alle brauchen. Welche Sprachen, legst du in {runtime} unter „Modelle“ fest. Ohne sie liest Windows mit seinen Stimmen vor.",
            "Own voices that run on this device: a package per language and the audio decoder they all need. You choose the languages in {runtime} under Models. Without them, Windows reads aloud with its voices.",
        ),
        note: NO_TEXT,
        packages: &["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"],
    },
    Group {
        id: "wakeword",
        title: Text::new("Weckwort", "Wake word"),
        help: Text::new(
            "Die Merkmalmodelle von openWakeWord und Silero VAD; die Phrase nimmst du selbst auf.",
            "The feature models of openWakeWord and Silero VAD; you record the phrase yourself.",
        ),
        note: NO_TEXT,
        packages: &["wakeword", "vad"],
    },
    Group {
        id: "search",
        title: Text::new("Einbettungen", "Embeddings"),
        help: Text::new(
            "Zwei Varianten für dieselbe Aufgabe, verwendet wird eine: EmbeddingGemma findet mehr, multilingual-e5 ist schneller. Ein Wechsel bettet die Notizen neu ein.",
            "Two variants for the same task, one of them is used: EmbeddingGemma finds more, multilingual-e5 is faster. Switching embeds the notes again.",
        ),
        note: NO_TEXT,
        packages: &["embed-gemma", "embed-e5"],
    },
    Group {
        id: "photos",
        title: Text::new("Fotosuche", "Photo search"),
        help: Text::new(
            "Erkennt, was Fotos zeigen, und vergibt Schlagwörter.",
            "Recognizes what photos show and tags them.",
        ),
        note: NO_TEXT,
        packages: &["photos"],
    },
];

/// Speech recognition without Whisper: one model, no choice.
const SPEECH_HELP_PARAKEET: Text = Text::new(
    "Silero VAD erkennt, wann du sprichst; Parakeet macht daraus Text.",
    "Silero VAD detects when you speak; Parakeet turns it into text.",
);

/// Whether this build can use the package: Whisper is a cargo feature, and offering a
/// download it cannot run would only confuse.
fn offered(id: &str) -> bool {
    id != "whisper" || EngineKind::Whisper.is_available()
}

/// The setting that picks a package among its alternatives, and its value for it.
fn variant(id: &str) -> Option<(&'static str, &'static str)> {
    if !EngineKind::Whisper.is_available() && matches!(id, "parakeet" | "whisper") {
        return None;
    }
    Some(match id {
        "parakeet" => ("speech.engine", SpeechEngineKind::Parakeet.as_str()),
        "whisper" => ("speech.engine", SpeechEngineKind::Whisper.as_str()),
        "embed-gemma" => ("runtime.embed.model", EmbedModelKind::Gemma.as_str()),
        "embed-e5" => ("runtime.embed.model", EmbedModelKind::E5.as_str()),
        _ => return None,
    })
}

/// The settings as they are on screen, saved or not, as this build follows them: which
/// variant is in use.
fn current_config() -> Config {
    let cfg = crate::settings::draft_config().unwrap_or_else(|| Config::load().config);
    effective_config(&cfg)
}

// Row states shared with ui/models.slint.
const COMPLETE: i32 = 0;
const MISSING: i32 = 1;
const INCOMPLETE: i32 = 2;
const DOWNLOADING: i32 = 3;
const VERIFYING: i32 = 4;
const FAILED: i32 = 5;

struct Ctl {
    /// Titles and help of [`GROUPS`], each with its packages.
    groups: Rc<VecModel<ModelGroup>>,
    /// The packages of each group, in the order of [`GROUPS`].
    rows: Vec<Rc<VecModel<ModelPackage>>>,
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

pub fn init(ui: &AppWindow) {
    let rows: Vec<Rc<VecModel<ModelPackage>>> =
        GROUPS.iter().map(|_| Rc::new(VecModel::default())).collect();
    let groups = Rc::new(VecModel::from(
        GROUPS
            .iter()
            .zip(&rows)
            .map(|(g, packages)| ModelGroup {
                id: g.id.into(),
                packages: ModelRc::from(packages.clone()),
                ..ModelGroup::default()
            })
            .collect::<Vec<_>>(),
    ));
    let state = ui.global::<ModelsState>();
    state.set_groups(ModelRc::from(groups.clone()));
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            groups,
            rows,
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
    state.on_use_variant(move |id| {
        if let Some((key, value)) = variant(&id) {
            crate::settings::choose(&w.unwrap(), key, value);
        }
    });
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

/// A tab with models became visible (or the user asked): read the folder again.
pub fn rescan(ui: &AppWindow) {
    let dir = emberwick_core::paths::models_dir();
    let state = ui.global::<ModelsState>();
    state.set_models_dir(dir.display().to_string().into());
    let config = current_config();
    with(|c| {
        for (i, g) in GROUPS.iter().enumerate() {
            let help = match g.id {
                "speech" if !EngineKind::Whisper.is_available() => SPEECH_HELP_PARAKEET,
                _ => g.help,
            };
            let group = ModelGroup {
                title: g.title.get().into(),
                // Texts are constants; the product name comes from its own.
                help: help.get().replace("{runtime}", emberwick_core::app::RUNTIME_DISPLAY_NAME).into(),
                note: g.note.get().into(),
                ..c.groups.row_data(i).unwrap_or_default()
            };
            if c.groups.row_data(i).is_none_or(|old| {
                (&old.title, &old.help, &old.note) != (&group.title, &group.help, &group.note)
            }) {
                c.groups.set_row_data(i, group);
            }
            let rows: Vec<ModelPackage> = g
                .packages
                .iter()
                .filter(|id| offered(id))
                .filter_map(|id| Package::by_id(id))
                .map(|p| {
                    // A running job owns its row until it finishes.
                    let running = c.jobs.contains_key(p.id).then(|| row_of(&c.rows[i], p.id)).flatten();
                    running.unwrap_or_else(|| status_row(p, &dir, &config, c.bad.get(p.id)))
                })
                .collect();
            emberwick_fluent::rows::update_eq(&c.rows[i], rows);
        }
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
        (State::Missing, _) if !p.published => (
            MISSING,
            tr!(
                "Nicht vorhanden. Das Paket wird erst nach der Prüfung der Lizenz veröffentlicht.",
                "Not installed. The package is published once its licence has been reviewed."
            )
            .to_string(),
        ),
        // The badge says it is missing and whether that matters.
        (State::Missing, _) => (MISSING, String::new()),
        // The badge says "Unvollständig"; the line says what is wrong.
        (State::Incomplete, _) => (INCOMPLETE, scan.problems.join(", ")),
    };
    let (badge, tone) = if state == FAILED {
        (tr!("Beschädigt", "Damaged").to_string(), Tone::Critical)
    } else {
        let (s, label) = need::standing(p, config, scan.state);
        (label, s.tone())
    };
    // The group says what it is for: "Spracherkennung: Silero VAD" is "Silero VAD".
    let name = p.name.get();
    let name = name.split_once(": ").map_or(name, |(_, short)| short);
    ModelPackage {
        id: p.id.into(),
        name: name.into(),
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
        languages: p.languages.describe().into(),
        published: p.published,
        terms: p.terms.as_ref().map(|t| t.note.get()).unwrap_or_default().into(),
        progress: 0.0,
        in_use: (p.in_use)(config),
        choosable: variant(p.id).is_some(),
        standing: badge.into(),
        standing_tone: tone_index(tone),
    }
}

/// `ModelPackage.standing-tone` in ui/models.slint.
fn tone_index(tone: Tone) -> i32 {
    match tone {
        Tone::Neutral => 0,
        Tone::Success => 1,
        Tone::Caution => 2,
        Tone::Critical => 3,
        Tone::Info => 4,
    }
}

/// The badge of a running job.
fn busy_badge(row: &mut ModelPackage, state: i32) {
    row.standing = match state {
        DOWNLOADING => tr!("Wird heruntergeladen …", "Downloading…"),
        _ => tr!("Wird geprüft …", "Verifying…"),
    }
    .into();
    row.standing_tone = tone_index(Tone::Info);
}

fn row_of(rows: &VecModel<ModelPackage>, id: &str) -> Option<ModelPackage> {
    rows.iter().find(|r| r.id == id)
}

/// Updates the package's row in every group that shows it.
fn set_row(id: &str, update: impl Fn(&mut ModelPackage)) {
    with(|c| {
        for rows in &c.rows {
            for i in 0..rows.row_count() {
                if let Some(mut row) = rows.row_data(i)
                    && row.id == id
                {
                    update(&mut row);
                    rows.set_row_data(i, row);
                }
            }
        }
    });
}

/// The settings changed, saved or not: mark the variants in use and what is needed.
pub fn settings_changed() {
    let config = current_config();
    with(|c| {
        for rows in &c.rows {
            for i in 0..rows.row_count() {
                let Some(mut row) = rows.row_data(i) else {
                    continue;
                };
                let Some(p) = Package::by_id(&row.id) else {
                    continue;
                };
                let before = row.clone();
                row.in_use = (p.in_use)(&config);
                // Running jobs and damaged files keep their badge.
                let state = match row.state {
                    COMPLETE => Some(State::Complete),
                    MISSING => Some(State::Missing),
                    INCOMPLETE => Some(State::Incomplete),
                    _ => None,
                };
                if let Some(state) = state {
                    let (s, label) = need::standing(p, &config, state);
                    row.standing = label.into();
                    row.standing_tone = tone_index(s.tone());
                }
                if row != before {
                    rows.set_row_data(i, row);
                }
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
        busy_badge(r, DOWNLOADING);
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
                    r.status = text.as_str().into();
                });
            });
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(pkg.id);
            match result {
                Ok(()) => {
                    with(|c| c.bad.remove(pkg.id));
                    rescan(&ui);
                    // A new voice belongs in the voice fields right away.
                    if pkg.id.starts_with("tts-") {
                        crate::settings::reread_voices(&ui);
                    }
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
                        r.status = e.as_str().into();
                        r.standing = tr!("Download fehlgeschlagen", "Download failed").into();
                        r.standing_tone = tone_index(Tone::Critical);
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
        busy_badge(r, VERIFYING);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PACKAGES;

    #[test]
    fn every_model_has_a_group() {
        for p in PACKAGES {
            assert!(
                GROUPS.iter().any(|g| g.packages.contains(&p.id)),
                "{} is in no group",
                p.id
            );
        }
        for g in &GROUPS {
            for id in g.packages {
                assert!(Package::by_id(id).is_some(), "{id}");
            }
            // A group without downloads says why.
            assert_eq!(g.packages.is_empty(), !g.note.de.is_empty(), "{}", g.id);
            assert_eq!(g.packages.is_empty(), g.help.de.is_empty(), "{}", g.id);
            assert_eq!(g.note.de.is_empty(), g.note.en.is_empty(), "{}", g.id);
            assert_eq!(g.help.de.is_empty(), g.help.en.is_empty(), "{}", g.id);
            assert!(!g.title.de.is_empty() && !g.title.en.is_empty());
        }
        let ids: Vec<&str> = GROUPS.iter().map(|g| g.id).collect();
        assert_eq!(ids, ["ocr", "speech", "tts", "wakeword", "search", "photos"], "ui/*.slint index them");
    }

    #[test]
    fn choosing_a_variant_puts_it_in_use() {
        for p in PACKAGES {
            let Some((key, value)) = variant(p.id) else {
                continue;
            };
            let (section, field) = key.rsplit_once('.').unwrap();
            let (config, problems) = Config::from_toml(&format!("[{section}]\n{field} = \"{value}\"\n"));
            assert!(problems.is_empty(), "{key}: {problems:?}");
            assert!((p.in_use)(&config), "{}", p.id);
            // Its alternatives are not.
            for other in PACKAGES.iter().filter(|o| o.id != p.id) {
                if variant(other.id).is_some_and(|(k, _)| k == key) {
                    assert!(!(other.in_use)(&config), "{} with {}", other.id, p.id);
                }
            }
        }
    }
}
