//! The main window: modules, models, approvals, wake words and the index.
//!
//! What the runtime knows (state of the modules, approvals, indexes) comes over the pipe
//! every few seconds; what the manager does itself (switches and the embedding model in
//! the settings, downloads, uninstalling) works on the files its role allows.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emberwick_core::config::{Config, EmbedModelKind};
use emberwick_core::{app, error, files, info, tr, warn};
use emberwick_fluent::rows;
use emberwick_fluent::{instance, win};
use emberwick_models::modules::{MODULES, Module};
use emberwick_models::need::{self, Tone};
use emberwick_speech::engine::{EngineKind, effective_config};
use emberwick_models::{Languages, PACKAGES, Package, State, human_size, language_name};
use emberwick_runtime_client::Error;
use emberwick_runtime_client::protocol::{code, method};
use serde_json::{Value, json};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};

use crate::rpc::{Live, Rpc, Worker};
use crate::{
    AppRow, ApprovalsState, FolderRow, IndexRow, IndexState, LanguageRow, ManagerState,
    ManagerWindow, ModelsState, ModuleRow, ModulesState, Options, PackageRow, WakeWordRow, WakeWordsState, format,
};

mod wake;

const PROPERTY: &str = "Emberwick.RuntimeManager";
/// How often the window asks the runtime for news; faster while an index syncs.
const REFRESH: Duration = Duration::from_secs(4);
const REFRESH_SYNCING: Duration = Duration::from_secs(1);

// Package row states shared with ui/manager.slint.
const COMPLETE: i32 = 0;
const MISSING: i32 = 1;
const INCOMPLETE: i32 = 2;
const DOWNLOADING: i32 = 3;
const VERIFYING: i32 = 4;
const FAILED: i32 = 5;

// Tones of a status badge.
const NEUTRAL: i32 = 0;
const GOOD: i32 = 1;
const CAUTION: i32 = 2;
const CRITICAL: i32 = 3;
const ACCENT: i32 = 4;

/// What the runtime reported last.
#[derive(Default)]
struct Snapshot {
    status: Option<Result<Value, Error>>,
    approvals: Option<Result<Value, Error>>,
    /// Only while the Weckwort page is shown.
    wakeword: Option<Result<Value, Error>>,
}

struct Ctl {
    worker: Worker,
    demo: bool,
    config: Config,
    snapshot: Snapshot,
    modules: Rc<VecModel<ModuleRow>>,
    packages: Rc<VecModel<PackageRow>>,
    apps: Rc<VecModel<AppRow>>,
    indexes: Rc<VecModel<IndexRow>>,
    wake_words: Rc<VecModel<WakeWordRow>>,
    /// Running downloads, checks, installs and uninstalls, by package or module id.
    jobs: HashMap<String, Arc<AtomicBool>>,
    /// Progress of a module's install or uninstall: fraction and text.
    module_progress: HashMap<String, (f32, String)>,
    /// Files that failed verification, fetched again by the next download.
    bad: HashMap<&'static str, Vec<String>>,
    refresh_timer: Timer,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
    static TOAST_TIMER: Timer = Timer::default();
}

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

impl Ctl {
    /// The settings as the runtime of this build follows them: which models count.
    fn followed(&self) -> Config {
        effective_config(&self.config)
    }
}

/// Whether this build can use the package: Whisper is a cargo feature, and offering a
/// download it cannot run would only confuse.
fn offered(p: &Package) -> bool {
    p.id != "whisper" || EngineKind::Whisper.is_available()
}

pub fn run(options: &Options, started: Instant) -> i32 {
    let mutex = format!("Local\\{}", PROPERTY);
    let _instance = if options.offscreen || options.demo {
        None
    } else {
        match instance::acquire(&mutex) {
            Some(i) => Some(i),
            None => {
                instance::activate_existing(PROPERTY, true);
                return 0;
            }
        }
    };

    let config = Config::load().config;
    emberwick_core::i18n::init(&config);
    let ui = match ManagerWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            error!("Fenster konnte nicht erstellt werden: {e}");
            return 1;
        }
    };
    // Slint takes the translation only once a component exists.
    crate::apply_language();
    let theme = crate::theme_of(options, &config);
    ui.invoke_set_theme(crate::theme_index(theme));
    ui.global::<ManagerState>()
        .set_app_name(app::RUNTIME_DISPLAY_NAME.into());

    let rpc: Box<dyn Rpc> = if options.demo {
        Box::new(crate::demo::Runtime::default())
    } else {
        Box::new(Live::default())
    };
    let modules = Rc::new(VecModel::<ModuleRow>::default());
    let packages = Rc::new(VecModel::<PackageRow>::default());
    ui.global::<ModulesState>()
        .set_modules(ModelRc::from(modules.clone()));
    ui.global::<ModelsState>()
        .set_packages(ModelRc::from(packages.clone()));
    // Refreshed in place every few seconds: see `emberwick_fluent::rows::update`.
    let apps = Rc::new(VecModel::<AppRow>::default());
    let indexes = Rc::new(VecModel::<IndexRow>::default());
    ui.global::<ApprovalsState>().set_apps(ModelRc::from(apps.clone()));
    ui.global::<IndexState>().set_indexes(ModelRc::from(indexes.clone()));
    let wake_words = Rc::new(VecModel::<WakeWordRow>::default());
    ui.global::<WakeWordsState>().set_phrases(ModelRc::from(wake_words.clone()));
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            worker: Worker::spawn(rpc),
            demo: options.demo,
            config,
            snapshot: Snapshot::default(),
            modules,
            packages,
            apps,
            indexes,
            wake_words,
            jobs: HashMap::new(),
            module_progress: HashMap::new(),
            bad: HashMap::new(),
            refresh_timer: Timer::default(),
        })
    });
    wire(&ui);
    wake::init(&ui);
    if let Some(page) = options.page {
        ui.global::<ManagerState>().set_page(page);
        update_notice(&ui);
    }
    show_local(&ui);
    refresh(&ui);

    let offscreen = options.offscreen;
    let dark = win::is_dark(theme);
    crate::when_native(&ui, move |_, hwnd| {
        win::style_title_bar(hwnd, dark);
        if !offscreen {
            instance::mark(hwnd, PROPERTY);
        }
    });
    let _dev = crate::finish_dev_run(&ui, options, started, "manager");
    let _quit = options.run_for.map(emberwick_fluent::bench::quit_after);
    if let Err(e) = ui.show() {
        error!("Fenster konnte nicht angezeigt werden: {e}");
        return 1;
    }
    if let Err(e) = slint::run_event_loop() {
        error!("Ereignisschleife beendet mit Fehler: {e}");
    }
    let _ = ui.hide();
    // Running downloads stop with the process; their `.part` files are resumed or
    // replaced by the next download.
    with(|c| {
        c.jobs
            .values()
            .for_each(|f| f.store(true, Ordering::Relaxed))
    });
    0
}

fn wire(ui: &ManagerWindow) {
    let state = ui.global::<ManagerState>();
    let w = ui.as_weak();
    state.on_page_changed(move |_| {
        if let Some(ui) = w.upgrade() {
            update_notice(&ui);
            show_local(&ui);
            refresh(&ui);
        }
    });
    let w = ui.as_weak();
    state.on_dismiss_toast(move || {
        if let Some(ui) = w.upgrade() {
            ui.global::<ManagerState>().set_toast(SharedString::new());
        }
    });
    let w = ui.as_weak();
    state.on_dialog_cancelled(move || {
        if let Some(ui) = w.upgrade() {
            ui.global::<ManagerState>().set_dialog_open(false);
        }
    });
    let w = ui.as_weak();
    state.on_dialog_confirmed(move |action| {
        let Some(ui) = w.upgrade() else { return };
        ui.global::<ManagerState>().set_dialog_open(false);
        confirmed(&ui, &action);
    });

    let modules = ui.global::<ModulesState>();
    let w = ui.as_weak();
    modules.on_set_enabled(move |id, on| {
        if let Some(ui) = w.upgrade() {
            set_enabled(&ui, &id, on);
        }
    });
    let w = ui.as_weak();
    modules.on_install(move |id| {
        if let Some(ui) = w.upgrade() {
            ask_install(&ui, &id);
        }
    });
    modules.on_cancel(|id| cancel(&id));
    let w = ui.as_weak();
    modules.on_uninstall(move |id| {
        if let Some(ui) = w.upgrade() {
            ask_uninstall(&ui, &id);
        }
    });

    let models = ui.global::<ModelsState>();
    let w = ui.as_weak();
    models.on_set_language(move |code, on| {
        if let Some(ui) = w.upgrade() {
            set_language(&ui, &code, on);
        }
    });
    let w = ui.as_weak();
    models.on_choose_embed_model(move |i| {
        if let Some(ui) = w.upgrade() {
            ask_embed_model(&ui, i);
        }
    });
    let w = ui.as_weak();
    models.on_download(move |id| {
        if let Some(ui) = w.upgrade()
            && let Some(p) = Package::by_id(&id)
        {
            download(&ui, &[p], None);
        }
    });
    models.on_cancel(|id| cancel(&id));
    let w = ui.as_weak();
    models.on_verify(move |id| {
        if let Some(ui) = w.upgrade() {
            verify(&ui, &id);
        }
    });
    let w = ui.as_weak();
    models.on_open_terms(move |id| {
        if let Some(t) = Package::by_id(&id).and_then(|p| p.terms.as_ref())
            && !emberwick_ui::clipboard::open_url(t.url)
            && let Some(ui) = w.upgrade()
        {
            toast(
                &ui,
                tr!(
                    "Der Link kann nicht geöffnet werden.",
                    "Can't open the link."
                ),
                CAUTION,
            );
        }
    });
    let w = ui.as_weak();
    models.on_open_folder(move || {
        let dir = emberwick_core::paths::models_dir();
        if !open_folder(&dir)
            && let Some(ui) = w.upgrade()
        {
            toast(
                &ui,
                tr!(
                    "Der Ordner existiert noch nicht.",
                    "The folder doesn't exist yet."
                ),
                NEUTRAL,
            );
        }
    });

    let w = ui.as_weak();
    ui.global::<ApprovalsState>().on_revoke(move |index, app| {
        if let Some(ui) = w.upgrade() {
            ask_revoke(&ui, &index, &app);
        }
    });
    let w = ui.as_weak();
    ui.global::<IndexState>().on_sync(move |index| {
        if let Some(ui) = w.upgrade() {
            sync(&ui, &index);
        }
    });

    let w = ui.as_weak();
    ui.window().on_close_requested(move || {
        let busy = with(|c| !c.jobs.is_empty()).unwrap_or(false);
        let Some(ui) = w.upgrade() else {
            return CloseRequestResponse::HideWindow;
        };
        if !busy {
            let _ = slint::quit_event_loop();
            return CloseRequestResponse::HideWindow;
        }
        confirm(
            &ui,
            tr!("Trotzdem beenden?", "Quit anyway?"),
            tr!(
                "Ein Download oder eine Deinstallation läuft noch. Beim Beenden wird der Download abgebrochen und muss später neu beginnen.",
                "A download or an uninstall is still running. If you quit, the download is cancelled and has to start over later."
            ),
            tr!("Beenden", "Quit"),
            "close",
        );
        CloseRequestResponse::KeepWindowShown
    });
}

fn confirmed(ui: &ManagerWindow, action: &str) {
    let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
    match verb {
        "close" => {
            let _ = slint::quit_event_loop();
        }
        "install" => install(ui, arg),
        "uninstall" => uninstall(ui, arg),
        "embed-model" => set_embed_model(ui, arg),
        "revoke" => {
            // The index, then the program as JSON; NUL is in neither (JSON escapes it).
            if let Some((index, app)) = arg.split_once('\0') {
                revoke(ui, index, app);
            }
        }
        "wake-revoke" => wake::revoke(ui, arg),
        "wake-delete" => wake::delete(ui, arg),
        other => warn!("Unbekannte Dialogaktion: {other}"),
    }
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

fn toast(ui: &ManagerWindow, text: &str, tone: i32) {
    let state = ui.global::<ManagerState>();
    state.set_toast(text.into());
    // InfoBar severities: 0 info, 1 success, 2 warning, 3 error.
    let severity = match tone {
        GOOD => 1,
        CAUTION => 2,
        CRITICAL => 3,
        _ => 0,
    };
    state.set_toast_severity(severity);
    let secs = if severity >= 2 { 10 } else { 4 };
    let weak = ui.as_weak();
    TOAST_TIMER.with(|t| {
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(secs),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<ManagerState>().set_toast(SharedString::new());
                }
            },
        )
    });
}

fn confirm(ui: &ManagerWindow, title: &str, text: &str, button: &str, action: &str) {
    let state = ui.global::<ManagerState>();
    state.set_dialog_title(title.into());
    state.set_dialog_text(text.into());
    state.set_dialog_confirm(button.into());
    state.set_dialog_action(action.into());
    state.set_dialog_open(true);
}

fn demo_only(ui: &ManagerWindow) -> bool {
    let demo = with(|c| c.demo).unwrap_or(false);
    if demo {
        toast(
            ui,
            tr!(
                "Demo: Es wird nichts geändert.",
                "Demo: nothing is changed."
            ),
            NEUTRAL,
        );
    }
    demo
}

/// The runtime's error as a sentence for the user.
fn problem(e: &Error) -> String {
    match e {
        Error::Rpc { message, .. } => message.clone(),
        Error::NotRunning { .. } | Error::Busy { .. } => tr!(
            "Die Laufzeit startet nicht. Ist {name} vollständig installiert?",
            "The runtime does not start. Is {name} fully installed?",
            name = app::RUNTIME_DISPLAY_NAME
        ),
        other => other.to_string(),
    }
}

fn is_not_manager(r: &Option<Result<Value, Error>>) -> bool {
    matches!(r, Some(Err(Error::Rpc { code: c, .. })) if *c == code::NOT_MANAGER)
}

/// Problems with the connection on every page; missing rights on the pages that need them.
fn update_notice(ui: &ManagerWindow) {
    let state = ui.global::<ManagerState>();
    let page = state.get_page();
    let (text, severity) = with(|c| {
        if let Some(Err(e)) = &c.snapshot.status {
            return (
                tr!(
                    "Die Laufzeit ist nicht erreichbar: {e}",
                    "Can't reach the runtime: {e}",
                    e = problem(e)
                ),
                3,
            );
        }
        if page >= 2 && (is_not_manager(&c.snapshot.approvals) || is_not_manager(&c.snapshot.wakeword)) {
            return (
                tr!(
                    "Die Laufzeit kennt dieses Programm nicht als ihre Verwaltung, deshalb bleiben Freigaben und Ordner verborgen. Das passiert, wenn die Verwaltung nicht aus dem Programmordner gestartet wurde.",
                    "The runtime doesn't know this program as its manager, so approvals and folders stay hidden. This happens when the manager wasn't started from the program folder."
                )
                .to_string(),
                2,
            );
        }
        if page >= 2
            && let Some(Err(e)) = &c.snapshot.approvals
        {
            return (problem(e), 2);
        }
        if page == wake::PAGE
            && let Some(Err(e)) = &c.snapshot.wakeword
        {
            return (problem(e), 2);
        }
        (String::new(), 0)
    })
    .unwrap_or_default();
    state.set_notice(text.into());
    state.set_notice_severity(severity);
}

// ---------------------------------------------------------------------------
// Refresh
// ---------------------------------------------------------------------------

/// Asks the runtime for its state, then shows it.
fn refresh(ui: &ManagerWindow) {
    let weak = ui.as_weak();
    let wake = wake::wanted(ui);
    with(|c| {
        c.worker.run(move |rpc| {
            let status = rpc.call(method::STATUS, json!({}));
            let approvals = if status.is_ok() {
                Some(rpc.call(method::APPROVALS_LIST, json!({})))
            } else {
                None
            };
            let wakeword = if status.is_ok() && wake {
                Some(rpc.call(method::WAKEWORD_APPROVALS, json!({})))
            } else {
                None
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                with(|c| {
                    c.snapshot = Snapshot {
                        status: Some(status),
                        approvals,
                        wakeword,
                    };
                });
                show_remote(&ui);
            });
        })
    });
}

/// After a change: a little later, so the runtime has taken it in.
fn refresh_soon(ui: &ManagerWindow) {
    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(300), move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui);
        }
    });
}

fn schedule_refresh(ui: &ManagerWindow, syncing: bool) {
    let weak = ui.as_weak();
    with(|c| {
        c.refresh_timer.start(
            slint::TimerMode::SingleShot,
            if syncing { REFRESH_SYNCING } else { REFRESH },
            move || {
                if let Some(ui) = weak.upgrade() {
                    refresh(&ui);
                }
            },
        )
    });
}

/// What the manager reads itself: settings and model folders.
fn show_local(ui: &ManagerWindow) {
    let dir = emberwick_core::paths::models_dir();
    let models = ui.global::<ModelsState>();
    models.set_models_dir(dir.display().to_string().into());
    with(|c| {
        c.config = Config::load().config;
        models.set_embed_model(match c.config.runtime.embed.model {
            EmbedModelKind::Gemma => 0,
            EmbedModelKind::E5 => 1,
        });
        let followed = c.followed();
        let package_rows: Vec<PackageRow> = PACKAGES
            .iter()
            .filter(|p| offered(p))
            .map(|p| {
                // A running job owns its row until it finishes.
                if c.jobs.contains_key(p.id)
                    && let Some(row) = c.packages.iter().find(|r| r.id == p.id)
                {
                    return row;
                }
                package_row(p, &dir, &followed, c.bad.get(p.id))
            })
            .collect();
        rows::update_eq(&c.packages, package_rows);
        let languages: Vec<LanguageRow> = emberwick_models::TTS_LANGUAGES
            .iter()
            .map(|code| LanguageRow {
                code: (*code).into(),
                name: language_name(code).into(),
                selected: c.config.runtime.speaks(code),
            })
            .collect();
        models.set_languages(ModelRc::new(VecModel::from(languages)));
        models.set_languages_note(languages_note(&followed).into());
    });
    models.set_switch_note(
        tr!(
            "Ein Wechsel bettet alle Notizen der freigegebenen Ordner mit dem neuen Modell neu ein, nur am Netzteil. Bis das fertig ist, findet die Suche nach Bedeutung in einem Ordner nichts; die Suche nach Stichworten geht weiter. Die Notizen werden dafür nicht neu gelesen.",
            "Switching embeds every note of the shared folders again with the new model, only on AC power. Until that is done, searching a folder by meaning finds nothing; keyword search keeps working. The notes aren't read again for this."
        )
        .into(),
    );
}

/// What each module covers of the chosen languages.
fn languages_note(config: &Config) -> String {
    let chosen: Vec<&str> = emberwick_models::TTS_LANGUAGES
        .iter()
        .copied()
        .filter(|l| config.runtime.speaks(l))
        .collect();
    if chosen.is_empty() {
        return tr!(
            "Keine Sprache gewählt: Vorgelesen wird mit den Stimmen von Windows.",
            "No language chosen: text is read aloud with the Windows voices."
        )
        .into();
    }
    let names = |list: &[&str]| list.iter().map(|l| language_name(l)).collect::<Vec<_>>().join(", ");
    let stt = Package::by_id(match config.speech.engine {
        emberwick_core::config::SpeechEngineKind::Parakeet => "parakeet",
        emberwick_core::config::SpeechEngineKind::Whisper => "whisper",
    });
    let mut parts = vec![tr!(
        "Vorlesen: eigene Stimmen für {langs}",
        "Read aloud: own voices for {langs}",
        langs = names(&chosen)
    )];
    if let Some(stt) = stt {
        let covered: Vec<&str> = chosen.iter().copied().filter(|l| stt.languages.covers(l)).collect();
        parts.push(tr!(
            "Spracherkennung: versteht {langs} ({all})",
            "Speech recognition: understands {langs} ({all})",
            langs = names(&covered),
            all = stt.languages.describe()
        ));
    }
    parts.push(tr!(
        "Texterkennung: {what}",
        "Text recognition: {what}",
        what = Languages::Latin.describe()
    ));
    parts.join(" · ")
}

fn set_language(ui: &ManagerWindow, code: &str, on: bool) {
    if demo_only(ui) {
        show_local(ui);
        return;
    }
    let code = code.to_string();
    let changed = change_config(|c| {
        c.runtime.languages.retain(|l| !l.trim().eq_ignore_ascii_case(&code));
        if on {
            c.runtime.languages.push(code.clone());
        }
        // Keep the order of the list the manager offers.
        c.runtime.languages.sort_by_key(|l| {
            emberwick_models::TTS_LANGUAGES
                .iter()
                .position(|x| x.eq_ignore_ascii_case(l))
                .unwrap_or(usize::MAX)
        });
    });
    match changed {
        Ok(config) => {
            info!("Sprachen: {:?}", config.runtime.languages);
            with(|c| c.config = config);
            show_local(ui);
            show_remote(ui);
        }
        Err(e) => toast(ui, &e, CRITICAL),
    }
}

fn package_row(
    p: &Package,
    dir: &std::path::Path,
    config: &Config,
    bad: Option<&Vec<String>>,
) -> PackageRow {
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
    let (standing, tone) = if state == FAILED {
        (tr!("Beschädigt", "Damaged").to_string(), CRITICAL)
    } else {
        let (s, label) = need::standing(p, config, scan.state);
        (label, tone_of(s.tone()))
    };
    PackageRow {
        id: p.id.into(),
        name: p.name.get().into(),
        purpose: p.purpose.get().into(),
        size: human_size(p.total_size()).into(),
        state,
        status: status.into(),
        terms: p
            .terms
            .as_ref()
            .map(|t| t.note.get())
            .unwrap_or_default()
            .into(),
        credit: credit(p).into(),
        published: p.published,
        progress: 0.0,
        standing: standing.into(),
        standing_tone: tone,
    }
}

/// A tone of the models crate as the badge tones of ui/manager.slint.
fn tone_of(tone: Tone) -> i32 {
    match tone {
        Tone::Neutral => NEUTRAL,
        Tone::Success => GOOD,
        Tone::Caution => CAUTION,
        Tone::Critical => CRITICAL,
        Tone::Info => ACCENT,
    }
}

/// Where a model comes from and under which licence: open licences such as CC BY 4.0
/// require the attribution wherever the model is offered.
fn credit(p: &Package) -> String {
    tr!(
        "Quelle: {source} · Lizenz: {license} · Sprachen: {languages}",
        "Source: {source} · Licence: {license} · Languages: {languages}",
        source = p.source.get(),
        license = p.license,
        languages = p.languages.describe()
    )
}

/// What the runtime reported: modules, approvals, indexes.
fn show_remote(ui: &ManagerWindow) {
    update_notice(ui);
    ui.global::<ModulesState>()
        .set_switch_label(Module::switch_label().into());
    let dir = emberwick_core::paths::models_dir();
    let syncing = with(|c| {
        let status = c.snapshot.status.as_ref().and_then(|r| r.as_ref().ok());
        let folders: Vec<Value> = c
            .snapshot
            .approvals
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|v| v["folders"].as_array().cloned())
            .unwrap_or_default();
        let module_rows: Vec<ModuleRow> = MODULES
            .iter()
            .map(|m| module_row(m, status.map(|s| &s["modules"][m.id]), &folders, &dir, c))
            .collect();
        rows::update_eq(&c.modules, module_rows);

        let approvals_known = matches!(c.snapshot.approvals, Some(Ok(_)));
        let approvals = ui.global::<ApprovalsState>();
        rows::update(&c.apps, app_rows(&folders), |a, b| {
            (&a.name, &a.exe, &a.dir) == (&b.name, &b.exe, &b.dir) && rows::same_rows(&a.folders, &b.folders)
        });
        approvals.set_loaded(approvals_known);
        let index = ui.global::<IndexState>();
        let index_rows: Vec<IndexRow> = folders.iter().map(index_row).collect();
        let syncing = index_rows.iter().any(|r| r.syncing);
        rows::update_eq(&c.indexes, index_rows);
        index.set_loaded(approvals_known);
        wake::show(ui, &c.wake_words, c.snapshot.wakeword.as_ref());
        syncing
    })
    .unwrap_or(false);
    schedule_refresh(ui, syncing);
}

fn glyph(id: &str) -> &'static str {
    match id {
        "ocr" => "\u{E8D2}",
        "stt" => "\u{E720}",
        "embed" => "\u{E8F1}",
        "tts" => "\u{E767}",
        "wakeword" => "\u{E8D6}",
        "photos" => "\u{E91B}",
        _ => "\u{E721}",
    }
}

/// What an approval lets a program read; approvals from before photos are for notes.
fn approval_content(a: &Value) -> Vec<String> {
    match a["content"].as_array() {
        Some(list) => list.iter().filter_map(|c| c.as_str().map(str::to_string)).collect(),
        None => vec!["notes".into()],
    }
}

/// Who uses a module. Screen search and the assistant load the text and speech models
/// themselves; the semantic search is used by the programs with approved folders, the
/// embedding model by those reading notes, the photo model by those reading photos.
fn users(m: &Module, folders: &[Value]) -> Vec<String> {
    let reading = |content: Option<&str>| {
        let mut names: Vec<String> = folders
            .iter()
            .flat_map(|f| f["apps"].as_array().cloned().unwrap_or_default())
            .filter(|a| content.is_none_or(|c| approval_content(a).iter().any(|x| x == c)))
            .map(|a| format::app_name(a["name"].as_str().unwrap_or_default()))
            .collect();
        names.sort();
        names.dedup();
        names
    };
    match m.id {
        "ocr" => vec![app::SCREEN_SEARCH.get().into(), app::ASSISTANT.get().into()],
        "stt" | "wakeword" => vec![app::ASSISTANT.get().into()],
        "embed" => reading(Some("notes")),
        "photos" => reading(Some("photos")),
        "index" => reading(None),
        _ => Vec::new(),
    }
}

fn module_row(
    m: &Module,
    status: Option<&Value>,
    folders: &[Value],
    dir: &std::path::Path,
    c: &Ctl,
) -> ModuleRow {
    // The runtime reads the same settings; what it reports is what holds.
    let enabled = status
        .and_then(|s| s["enabled"].as_bool())
        .unwrap_or_else(|| m.enabled(&c.config));
    let missing: Vec<&Package> = m
        .missing(&c.followed(), dir)
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    let installed = missing.is_empty();
    let present: u64 = m
        .packages
        .iter()
        .filter_map(|id| Package::by_id(id))
        .map(|p| p.scan(dir).present)
        .sum();
    let index_bytes: u64 = if m.id == "index" {
        folders.iter().filter_map(|f| f["db_bytes"].as_u64()).sum()
    } else {
        0
    };
    let state = status
        .and_then(|s| s["state"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            match (installed, enabled) {
                (false, _) => "not_installed",
                (true, false) => "disabled",
                (true, true) => "idle",
            }
            .to_string()
        });
    let (status_text, tone) = match state.as_str() {
        "not_installed" => (tr!("Nicht installiert", "Not installed"), CAUTION),
        "disabled" => (tr!("Ausgeschaltet", "Off"), NEUTRAL),
        "unavailable" => (tr!("Nicht verfügbar", "Unavailable"), CRITICAL),
        "loading" => (tr!("Wird geladen", "Loading"), ACCENT),
        "loaded" => (tr!("Im Arbeitsspeicher", "In memory"), ACCENT),
        _ => (tr!("Bereit", "Ready"), GOOD),
    };
    let mut details = Vec::new();
    if present + index_bytes > 0 {
        details.push(tr!(
            "Belegt {size}",
            "Uses {size}",
            size = human_size(present + index_bytes)
        ));
    }
    if m.id == "index" && !folders.is_empty() {
        details.push(tr!("{n} Ordner", "{n} folders", n = folders.len()));
    }
    // Nothing is required: say which voices speak and where the local ones come from.
    if m.id == "tts" {
        let local: Vec<String> = emberwick_models::TTS_LANGUAGES
            .iter()
            .filter(|l| {
                emberwick_models::tts_package(l).is_some_and(|p| p.scan(dir).state == State::Complete)
            })
            .map(|l| language_name(l))
            .collect();
        let mimi = Package::by_id("tts-pocket-mimi").is_some_and(|p| p.scan(dir).state == State::Complete);
        if local.is_empty() || !mimi {
            details.push(tr!(
                "Nutzt die Stimmen von Windows; eigene Stimmen je Sprache unter „Modelle“",
                "Uses the Windows voices; own voices per language on the Models page"
            ).to_string());
        } else {
            details.push(tr!(
                "Eigene Stimmen (Pocket TTS): {langs}; sonst die Stimmen von Windows",
                "Own voices (Pocket TTS): {langs}; otherwise the Windows voices",
                langs = local.join(", ")
            ));
        }
    }
    if m.id == "wakeword" {
        details.push(tr!("Nutzt Silero VAD aus der Spracherkennung", "Uses Silero VAD from speech recognition").to_string());
        if let Some(l) = status.map(|s| &s["listening"]) {
            match (l["state"].as_str(), l["reason"].as_str()) {
                (Some("listening"), _) => details.push(tr!("Hört gerade zu", "Listening right now").to_string()),
                (Some("paused"), _) => details.push(tr!("Zuhören pausiert", "Listening paused").to_string()),
                _ => {}
            }
        }
    }
    let users = users(m, folders);
    if !users.is_empty() {
        details.push(tr!(
            "Genutzt von: {apps}",
            "Used by: {apps}",
            apps = users.join(", ")
        ));
    }
    let missing_size: u64 = missing
        .iter()
        .map(|p| p.incomplete_files(dir).iter().map(|f| f.size).sum::<u64>())
        .sum();
    let busy = c.jobs.contains_key(m.id);
    let (progress, progress_text) = c.module_progress.get(m.id).cloned().unwrap_or_default();
    ModuleRow {
        id: m.id.into(),
        name: m.name().into(),
        description: m.description().into(),
        glyph: glyph(m.id).into(),
        status: status_text.into(),
        tone,
        details: details.join(" · ").into(),
        installed,
        enabled,
        switch_help: m.switch_help().into(),
        downloadable: !installed,
        install_text: tr!(
            "Installieren ({size})",
            "Install ({size})",
            size = human_size(missing_size)
        )
        .into(),
        removable: present > 0 || (m.id == "index" && (!folders.is_empty() || index_bytes > 0)),
        busy,
        progress,
        progress_text: progress_text.into(),
    }
}

/// The program of an approval without its date and origin: what `approvals.revoke` takes back.
fn app_identity(a: &Value) -> Value {
    let mut id = a.clone();
    if let Some(o) = id.as_object_mut() {
        o.remove("approved_ms");
        o.remove("via");
    }
    id
}

#[derive(Default)]
struct AppGroup {
    name: String,
    exes: Vec<String>,
    dir: String,
    folders: Vec<FolderRow>,
}

fn app_rows(folders: &[Value]) -> Vec<AppRow> {
    // By name and program folder if the runtime names one, else by name and program
    // file; in the order of their names.
    let mut by_app: BTreeMap<(String, String), AppGroup> = BTreeMap::new();
    for f in folders {
        for a in f["apps"].as_array().into_iter().flatten() {
            let name = a["name"].as_str().unwrap_or_default().to_string();
            let exe = a["exe"].as_str().unwrap_or_default().to_string();
            let dir = a["dir"].as_str().unwrap_or_default().to_string();
            let key = (
                name.clone(),
                if dir.is_empty() {
                    exe.clone()
                } else {
                    dir.to_lowercase()
                },
            );
            let group = by_app.entry(key).or_insert_with(|| AppGroup {
                name,
                dir,
                ..AppGroup::default()
            });
            if !group.exes.iter().any(|e| e.eq_ignore_ascii_case(&exe)) {
                group.exes.push(exe);
            }
            let since = a["approved_ms"]
                .as_i64()
                .map(format::when)
                .unwrap_or_default();
            let content = approval_content(a);
            let what = match (content.iter().any(|c| c == "notes"), content.iter().any(|c| c == "photos")) {
                (true, true) => tr!("Notizen und Fotos", "Notes and photos"),
                (false, true) => tr!("Fotos", "Photos"),
                _ => tr!("Notizen", "Notes"),
            };
            let since = if a["via"] == "dev-auto-approve" {
                tr!(
                    "Ohne Rückfrage freigegeben (Entwicklung) am {when}",
                    "Approved without asking (development) on {when}",
                    when = since
                )
            } else {
                tr!("Freigegeben am {when}", "Approved on {when}", when = since)
            };
            group.folders.push(FolderRow {
                index: f["index"].as_str().unwrap_or_default().into(),
                path: f["path"].as_str().unwrap_or_default().into(),
                since: format!("{what} · {since}").into(),
                app: app_identity(a).to_string().into(),
            });
        }
    }
    by_app
        .into_values()
        .map(|g| AppRow {
            name: format::app_name(&g.name).into(),
            exe: g.exes.join("\n").into(),
            dir: g.dir.into(),
            folders: ModelRc::new(VecModel::from(g.folders)),
        })
        .collect()
}

fn index_row(f: &Value) -> IndexRow {
    let state = f["state"].as_str().unwrap_or("new");
    let n = |k: &str| f[k].as_u64().unwrap_or(0);
    let (status, tone) = match state {
        "ready" => (tr!("Aktuell", "Up to date"), GOOD),
        "syncing" => (tr!("Wird abgeglichen", "Syncing"), ACCENT),
        "queued" => (tr!("Wartet auf Abgleich", "Waiting to sync"), ACCENT),
        "pending" => (
            tr!(
                "Wartet auf Netzteil oder Modell",
                "Waiting for power or model"
            ),
            CAUTION,
        ),
        _ => (tr!("Noch nicht abgeglichen", "Not synced yet"), NEUTRAL),
    };
    let mut details = Vec::new();
    // A folder shared only for photos has no notes to count, and the other way round.
    if f.get("files").is_some() {
        details.push(tr!("{n} Notizen", "{n} notes", n = format::count(n("files"))));
        details.push(tr!(
            "{n} Abschnitte",
            "{n} sections",
            n = format::count(n("chunks"))
        ));
    }
    let photos = &f["photos"];
    if photos.is_object() {
        let p = |k: &str| photos[k].as_u64().unwrap_or(0);
        details.push(tr!("{n} Fotos", "{n} photos", n = format::count(p("embedded"))));
        let skipped: u64 = photos["skipped"]
            .as_object()
            .map_or(0, |o| o.values().filter_map(Value::as_u64).sum());
        if skipped > 0 {
            details.push(tr!(
                "{n} übersprungen",
                "{n} skipped",
                n = format::count(skipped)
            ));
        }
        if p("pending") > 0 {
            details.push(tr!(
                "{n} Fotos warten",
                "{n} photos waiting",
                n = format::count(p("pending"))
            ));
        }
    }
    if let Some(bytes) = f["db_bytes"].as_u64() {
        details.push(human_size(bytes));
    }
    if n("pending_chunks") > 0 {
        details.push(tr!(
            "{n} Abschnitte warten",
            "{n} sections waiting",
            n = format::count(n("pending_chunks"))
        ));
    }
    details.push(match f["synced_at"].as_i64() {
        Some(ms) => tr!(
            "zuletzt abgeglichen {when}",
            "last synced {when}",
            when = format::when(ms)
        ),
        None => tr!("noch nie abgeglichen", "never synced").to_string(),
    });
    let apps: Vec<String> = f["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| format::app_name(a["name"].as_str().unwrap_or_default()))
        .collect();
    let sync = &f["sync"];
    let progress = match (sync["done"].as_f64(), sync["total"].as_f64()) {
        (Some(d), Some(t)) if t > 0.0 => (d / t) as f32,
        _ => 0.0,
    };
    IndexRow {
        index: f["index"].as_str().unwrap_or_default().into(),
        path: f["path"].as_str().unwrap_or_default().into(),
        status: status.into(),
        tone,
        details: details.join(" · ").into(),
        apps: tr!(
            "Programme: {apps}",
            "Programs: {apps}",
            apps = apps.join(", ")
        )
        .into(),
        syncing: matches!(state, "syncing" | "queued"),
        progress,
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Changes one thing in the settings file, read fresh: the app may have saved others.
fn change_config(change: impl FnOnce(&mut Config)) -> Result<Config, String> {
    let loaded = Config::load();
    if loaded.missing {
        return Err(tr!(
            "Die Einstellungen fehlen. Das Setup legt sie an.",
            "The settings are missing. The setup creates them."
        )
        .into());
    }
    let mut config = loaded.config;
    change(&mut config);
    // In place: the role may change the file, not create others next to it.
    files::write(&loaded.path, config.to_toml()).map_err(|e| e.to_string())?;
    Ok(config)
}

fn module_switch<'a>(config: &'a mut Config, id: &str) -> Option<&'a mut bool> {
    let r = &mut config.runtime;
    Some(match id {
        "ocr" => &mut r.ocr.enabled,
        "stt" => &mut r.stt.enabled,
        "embed" => &mut r.embed.enabled,
        "index" => &mut r.index.enabled,
        "tts" => &mut r.tts.enabled,
        "wakeword" => &mut r.wakeword.enabled,
        "photos" => &mut r.photos.enabled,
        _ => return None,
    })
}

fn set_enabled(ui: &ManagerWindow, id: &str, on: bool) {
    if demo_only(ui) {
        show_remote(ui);
        return;
    }
    match change_config(|c| {
        if let Some(flag) = module_switch(c, id) {
            *flag = on;
        }
    }) {
        Ok(config) => {
            info!(
                "Modul {id}: {}",
                if on { "eingeschaltet" } else { "ausgeschaltet" }
            );
            with(|c| {
                c.config = config;
                // Until the runtime reports it: the switch must not flip back meanwhile.
                if let Some(Ok(status)) = c.snapshot.status.as_mut() {
                    status["modules"][id]["enabled"] = json!(on);
                }
            });
            show_remote(ui);
            refresh_soon(ui);
        }
        Err(e) => {
            toast(ui, &e, CRITICAL);
            show_remote(ui);
        }
    }
}

fn ask_embed_model(ui: &ManagerWindow, choice: i32) {
    let kind = if choice == 0 {
        EmbedModelKind::Gemma
    } else {
        EmbedModelKind::E5
    };
    if with(|c| c.config.runtime.embed.model == kind).unwrap_or(true) {
        return;
    }
    let has_folders = with(|c| {
        c.snapshot
            .approvals
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .is_some_and(|v| v["folders"].as_array().is_some_and(|a| !a.is_empty()))
    })
    .unwrap_or(false);
    let mut text = if has_folders {
        tr!(
            "Alle Notizen werden mit dem neuen Modell neu eingebettet, nur am Netzteil (EmbeddingGemma braucht etwa 15 Minuten für 2.000 Notizen, multilingual-e5 etwa eine). Bis dahin findet die Suche nach Bedeutung nichts; die Suche nach Stichworten geht weiter.",
            "Every note is embedded again with the new model, only on AC power (EmbeddingGemma takes about 15 minutes for 2,000 notes, multilingual-e5 about one). Until then searching by meaning finds nothing; keyword search keeps working."
        )
        .to_string()
    } else {
        tr!(
            "Programme, die Texte einbetten lassen, bekommen danach Vektoren des neuen Modells.",
            "Programs that have texts embedded get vectors of the new model from then on."
        )
        .to_string()
    };
    if kind == EmbedModelKind::Gemma
        && let Some(terms) = Package::by_id("embed-gemma").and_then(|p| p.terms.as_ref())
    {
        text = format!("{text}\n\n{}", terms.note.get());
    }
    confirm(
        ui,
        tr!("Modell wechseln?", "Switch the model?"),
        &text,
        tr!("Wechseln", "Switch"),
        &format!("embed-model:{choice}"),
    );
    // The choice shows only once it is made.
    show_local(ui);
}

fn set_embed_model(ui: &ManagerWindow, choice: &str) {
    if demo_only(ui) {
        return;
    }
    let kind = if choice == "0" {
        EmbedModelKind::Gemma
    } else {
        EmbedModelKind::E5
    };
    match change_config(|c| c.runtime.embed.model = kind) {
        Ok(config) => {
            info!("Einbettungsmodell: {kind:?}");
            let ready = Module::by_id("embed")
                .is_some_and(|m| m.installed(&config, &emberwick_core::paths::models_dir()));
            with(|c| c.config = config);
            show_local(ui);
            if ready {
                // Re-embedding starts now instead of with the next scheduled sync.
                with(|c| {
                    c.worker.run(|rpc| {
                        if let Err(e) = rpc.call(method::INDEX_SYNC, json!({ "all": true })) {
                            warn!("Abgleich nach Modellwechsel: {e}");
                        }
                    })
                });
                toast(
                    ui,
                    tr!(
                        "Das Modell ist gewechselt. Die Ordner werden neu eingebettet.",
                        "The model is switched. The folders are being embedded again."
                    ),
                    GOOD,
                );
            } else {
                toast(
                    ui,
                    tr!(
                        "Das Modell ist gewechselt. Lade es unten herunter, damit die Suche nach Bedeutung wieder geht.",
                        "The model is switched. Download it below so searching by meaning works again."
                    ),
                    CAUTION,
                );
            }
            refresh_soon(ui);
        }
        Err(e) => toast(ui, &e, CRITICAL),
    }
}

// ---------------------------------------------------------------------------
// Downloads, install, uninstall
// ---------------------------------------------------------------------------

fn start_job(id: &str) -> Option<Arc<AtomicBool>> {
    with(|c| {
        if c.jobs.contains_key(id) {
            return None;
        }
        let flag = Arc::new(AtomicBool::new(false));
        c.jobs.insert(id.to_string(), flag.clone());
        Some(flag)
    })
    .flatten()
}

fn end_job(id: &str) {
    with(|c| {
        c.jobs.remove(id);
        c.module_progress.remove(id);
    });
}

fn cancel(id: &str) {
    with(|c| {
        if let Some(flag) = c.jobs.get(id) {
            flag.store(true, Ordering::Relaxed);
        }
    });
}

fn set_package_row(id: &str, update: impl FnOnce(&mut PackageRow)) {
    with(|c| {
        for i in 0..c.packages.row_count() {
            if let Some(mut row) = c.packages.row_data(i)
                && row.id == id
            {
                update(&mut row);
                c.packages.set_row_data(i, row);
                return;
            }
        }
    });
}

fn set_module_progress(ui: &ManagerWindow, id: &str, fraction: f32, text: String) {
    with(|c| c.module_progress.insert(id.to_string(), (fraction, text)));
    show_remote(ui);
}

/// Progress at most ten times a second.
struct Throttle(Option<Instant>);

impl Throttle {
    fn due(&mut self) -> bool {
        let now = Instant::now();
        if self
            .0
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(100))
        {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

fn open_folder(dir: &std::path::Path) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, w};
    // The shell opens it: only a folder this program may read.
    if files::check(files::Op::ListDir, dir).is_err() || !files::is_dir(dir) {
        return false;
    }
    // SAFETY: the strings outlive the call.
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(dir.as_os_str()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    // The shell reports success as a value greater than 32.
    r.0 as usize > 32
}

fn ask_install(ui: &ManagerWindow, id: &str) {
    let Some(m) = Module::by_id(id) else { return };
    let config = with(|c| c.followed()).unwrap_or_default();
    let dir = emberwick_core::paths::models_dir();
    let terms: Vec<String> = m
        .missing(&config, &dir)
        .iter()
        .filter_map(|(p, _)| p.terms.as_ref().map(|t| t.note.get().to_string()))
        .collect();
    if terms.is_empty() {
        install(ui, id);
        return;
    }
    confirm(
        ui,
        &tr!("{name} installieren?", "Install {name}?", name = m.name()),
        &terms.join("\n\n"),
        tr!("Herunterladen", "Download"),
        &format!("install:{id}"),
    );
}

/// Downloads the packages the module needs with these settings.
fn install(ui: &ManagerWindow, id: &str) {
    if demo_only(ui) {
        return;
    }
    let Some(m) = Module::by_id(id) else { return };
    let config = with(|c| c.followed()).unwrap_or_default();
    let dir = emberwick_core::paths::models_dir();
    let packages: Vec<&'static Package> = m
        .missing(&config, &dir)
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    download(ui, &packages, Some(m.id));
}

/// Downloads `packages` one after another; `module` shows the progress on its card.
fn download(ui: &ManagerWindow, packages: &[&'static Package], module: Option<&'static str>) {
    if demo_only(ui) || packages.is_empty() {
        return;
    }
    let job = module.unwrap_or(packages[0].id);
    let Some(cancel) = start_job(job) else { return };
    let packages: Vec<&'static Package> = packages.to_vec();
    for p in &packages {
        set_package_row(p.id, |r| {
            r.state = DOWNLOADING;
            r.progress = 0.0;
            r.status = tr!("Verbindung wird aufgebaut …", "Connecting…").into();
            r.standing = tr!("Wird heruntergeladen …", "Downloading…").into();
            r.standing_tone = ACCENT;
        });
    }
    if let Some(m) = module {
        set_module_progress(
            ui,
            m,
            0.0,
            tr!("Verbindung wird aufgebaut …", "Connecting…").into(),
        );
    }
    let force: HashMap<&'static str, Vec<String>> = with(|c| c.bad.clone()).unwrap_or_default();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let dir = emberwick_core::paths::models_dir();
        let total: u64 = packages.iter().map(|p| p.total_size()).sum();
        let mut before = 0u64;
        let mut result = Ok(());
        for p in &packages {
            info!("Download gestartet: {}", p.id);
            let mut throttle = Throttle(None);
            let w = weak.clone();
            let pid = p.id;
            let offset = before;
            let r = emberwick_models::download(
                p,
                &dir,
                force.get(p.id).map(Vec::as_slice).unwrap_or_default(),
                &cancel,
                &mut |done, of| {
                    if !throttle.due() {
                        return;
                    }
                    let text = tr!(
                        "{done} von {total}",
                        "{done} of {total}",
                        done = human_size(done),
                        total = human_size(of)
                    );
                    let fraction = if of > 0 { done as f32 / of as f32 } else { 0.0 };
                    let overall = if total > 0 {
                        (offset + done) as f32 / total as f32
                    } else {
                        0.0
                    };
                    let _ = w.upgrade_in_event_loop(move |ui| {
                        set_package_row(pid, |r| {
                            r.progress = fraction;
                            r.status = text.clone().into();
                        });
                        if let Some(m) = module {
                            set_module_progress(&ui, m, overall, text);
                        }
                    });
                },
            );
            before += p.total_size();
            if let Err(e) = r {
                result = Err((*p, e));
                break;
            }
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(job);
            match result {
                Ok(()) => {
                    for p in &packages {
                        with(|c| c.bad.remove(p.id));
                    }
                    show_local(&ui);
                    let name = module
                        .and_then(Module::by_id)
                        .map(|m| m.name())
                        .unwrap_or_else(|| packages[0].name.get());
                    toast(
                        &ui,
                        &tr!("{name} ist bereit.", "{name} is ready.", name = name),
                        GOOD,
                    );
                }
                Err((_, e)) if emberwick_models::download::is_cancelled(&e) => {
                    show_local(&ui);
                    toast(
                        &ui,
                        tr!("Download abgebrochen.", "Download cancelled."),
                        NEUTRAL,
                    );
                }
                Err((p, e)) => {
                    warn!("Download {} fehlgeschlagen: {e}", p.id);
                    show_local(&ui);
                    set_package_row(p.id, |r| {
                        r.state = FAILED;
                        r.status = e.clone().into();
                        r.standing = tr!("Download fehlgeschlagen", "Download failed").into();
                        r.standing_tone = CRITICAL;
                    });
                    toast(&ui, &e, CRITICAL);
                }
            }
            refresh_soon(&ui);
        });
    });
}

fn verify(ui: &ManagerWindow, id: &str) {
    let Some(pkg) = Package::by_id(id) else {
        return;
    };
    let Some(cancel) = start_job(pkg.id) else {
        return;
    };
    set_package_row(pkg.id, |r| {
        r.state = VERIFYING;
        r.progress = 0.0;
        r.status = tr!("Prüfsummen werden berechnet …", "Calculating checksums…").into();
        r.standing = tr!("Wird geprüft …", "Verifying…").into();
        r.standing_tone = ACCENT;
    });
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let dir = emberwick_core::paths::models_dir();
        let mut throttle = Throttle(None);
        let w = weak.clone();
        let result = emberwick_models::verify(pkg, &dir, &cancel, &mut |done, total| {
            if !throttle.due() {
                return;
            }
            let fraction = if total > 0 {
                done as f32 / total as f32
            } else {
                0.0
            };
            let _ = w.upgrade_in_event_loop(move |_| {
                set_package_row(pkg.id, |r| r.progress = fraction);
            });
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(pkg.id);
            match result {
                Ok(bad) if bad.is_empty() => {
                    with(|c| c.bad.remove(pkg.id));
                    show_local(&ui);
                    set_package_row(pkg.id, |r| {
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
                    warn!("Modell {} beschädigt: {}", pkg.id, bad.join(", "));
                    with(|c| c.bad.insert(pkg.id, bad));
                    show_local(&ui);
                }
                Err(e) => {
                    show_local(&ui);
                    if !emberwick_models::download::is_cancelled(&e) {
                        toast(
                            &ui,
                            &tr!("Prüfen fehlgeschlagen: {e}", "Check failed: {e}", e = e),
                            CAUTION,
                        );
                    }
                }
            }
        });
    });
}

fn ask_uninstall(ui: &ManagerWindow, id: &str) {
    let Some(m) = Module::by_id(id) else { return };
    let text = match m.id {
        "ocr" => tr!(
            "Die Modelle der Texterkennung werden gelöscht. Auch {search} und {assistant} nutzen sie und können danach keinen Text mehr erkennen, bis sie neu geladen sind.",
            "The text recognition models are deleted. {search} and {assistant} use them as well and can't recognize text until they are downloaded again.",
            search = app::SCREEN_SEARCH.get(),
            assistant = app::ASSISTANT.get()
        ),
        "stt" => tr!(
            "Die Modelle der Spracherkennung werden gelöscht. Auch {assistant} nutzt sie und versteht danach keine Sprache mehr, bis sie neu geladen sind.",
            "The speech recognition models are deleted. {assistant} uses them as well and can't understand speech until they are downloaded again.",
            assistant = app::ASSISTANT.get()
        ),
        "embed" => tr!(
            "Die Einbettungsmodelle werden gelöscht. Die Suche nach Bedeutung geht danach nicht mehr, die Suche nach Stichworten schon.",
            "The embedding models are deleted. Searching by meaning stops working; keyword search keeps working."
        )
        .to_string(),
        "index" => tr!(
            "Alle Freigaben und Suchindizes werden gelöscht. Programme müssen danach wieder um Erlaubnis fragen; deine Notizen bleiben, wie sie sind.",
            "All approvals and search indexes are deleted. Programs have to ask again afterwards; your notes stay as they are."
        )
        .to_string(),
        "wakeword" => tr!(
            "Die Weckwort-Modelle, alle gespeicherten Aufnahmen-Merkmale und das Protokoll der Auslösungen werden gelöscht. Silero VAD bleibt erhalten, es gehört zur Spracherkennung.",
            "The wake word models, all stored recording features and the trigger log are deleted. Silero VAD stays; it belongs to speech recognition."
        )
        .to_string(),
        "tts" => tr!(
            "Die eigenen Stimmen (Pocket TTS) werden gelöscht. Vorgelesen wird danach mit den Stimmen von Windows.",
            "The own voices (Pocket TTS) are deleted. Text is then read aloud with the Windows voices."
        )
        .to_string(),
        _ => return,
    };
    confirm(
        ui,
        &tr!(
            "{name} deinstallieren?",
            "Uninstall {name}?",
            name = m.name()
        ),
        &text,
        tr!("Deinstallieren", "Uninstall"),
        &format!("uninstall:{id}"),
    );
}

/// Switches the module off so the runtime lets go of its files, lets the runtime revoke
/// what it holds (index), deletes what the manifest names, and switches it on again so a
/// later install works at once.
fn uninstall(ui: &ManagerWindow, id: &str) {
    if demo_only(ui) {
        return;
    }
    let Some(m) = Module::by_id(id) else { return };
    let Some(_flag) = start_job(m.id) else { return };
    set_module_progress(
        ui,
        m.id,
        0.0,
        tr!("Wird deinstalliert …", "Uninstalling…").into(),
    );
    let was_on = with(|c| m.enabled(&c.config)).unwrap_or(true);
    if let Err(e) = change_config(|c| {
        if let Some(flag) = module_switch(c, m.id) {
            *flag = false;
        }
    }) {
        end_job(m.id);
        toast(ui, &e, CRITICAL);
        show_remote(ui);
        return;
    }
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            // Reads the switch again and drops the model.
            let _ = rpc.call(method::STATUS, json!({}));
            if m.id == "index"
                && let Ok(list) = rpc.call(method::APPROVALS_LIST, json!({}))
            {
                for f in list["folders"].as_array().into_iter().flatten() {
                    if let Err(e) =
                        rpc.call(method::APPROVALS_REVOKE, json!({ "index": f["index"] }))
                    {
                        warn!("Freigabe {} nicht widerrufen: {e}", f["index"]);
                    }
                }
            }
            let removed = crate::uninstall::remove_module(
                m,
                &emberwick_core::paths::models_dir(),
                &emberwick_core::paths::data_dir(),
            );
            let _ = weak.upgrade_in_event_loop(move |ui| {
                end_job(m.id);
                if let Err(e) = change_config(|c| {
                    if let Some(flag) = module_switch(c, m.id) {
                        *flag = was_on;
                    }
                }) {
                    warn!("Schalter von {} nicht zurückgesetzt: {e}", m.id);
                }
                info!(
                    "Modul {} deinstalliert: {} Dateien, {}",
                    m.id,
                    removed.files,
                    human_size(removed.bytes)
                );
                show_local(&ui);
                if removed.problems.is_empty() {
                    toast(
                        &ui,
                        &tr!(
                            "{name} ist deinstalliert ({size} frei).",
                            "{name} is uninstalled ({size} freed).",
                            name = m.name(),
                            size = human_size(removed.bytes)
                        ),
                        GOOD,
                    );
                } else {
                    for p in &removed.problems {
                        warn!("Deinstallation {}: {p}", m.id);
                    }
                    toast(
                        &ui,
                        &tr!(
                            "Nicht alles ließ sich löschen: {first}",
                            "Not everything could be deleted: {first}",
                            first = removed.problems[0]
                        ),
                        CAUTION,
                    );
                }
                refresh_soon(&ui);
            });
        })
    });
}

// ---------------------------------------------------------------------------
// Approvals and the index
// ---------------------------------------------------------------------------

fn ask_revoke(ui: &ManagerWindow, index: &str, app: &str) {
    let name = serde_json::from_str::<Value>(app)
        .ok()
        .and_then(|a| a["name"].as_str().map(str::to_string))
        .unwrap_or_default();
    let path = with(|c| {
        c.snapshot
            .approvals
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|v| {
                v["folders"]
                    .as_array()?
                    .iter()
                    .find(|f| f["index"] == index)
                    .and_then(|f| f["path"].as_str().map(str::to_string))
            })
    })
    .flatten()
    .unwrap_or_default();
    confirm(
        ui,
        tr!("Freigabe widerrufen?", "Revoke access?"),
        &tr!(
            "„{app}“ kann {path} danach nicht mehr durchsuchen und muss neu fragen. Nutzt kein anderes Programm den Ordner, wird sein Index gelöscht.",
            "\"{app}\" can no longer search {path} and has to ask again. If no other program uses the folder, its index is deleted.",
            app = format::app_name(&name),
            path = path
        ),
        tr!("Widerrufen", "Revoke"),
        &format!("revoke:{index}\0{app}"),
    );
}

fn revoke(ui: &ManagerWindow, index: &str, app: &str) {
    let Ok(app) = serde_json::from_str::<Value>(app) else {
        warn!("Freigabe widerrufen: Programm nicht lesbar");
        return;
    };
    let params = json!({ "index": index, "app": app });
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::APPROVALS_REVOKE, params);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                match r {
                    Ok(_) => toast(
                        &ui,
                        tr!("Die Freigabe ist widerrufen.", "Access is revoked."),
                        GOOD,
                    ),
                    Err(e) => toast(&ui, &problem(&e), CRITICAL),
                }
                refresh(&ui);
            });
        })
    });
}

fn sync(ui: &ManagerWindow, index: &str) {
    let params = json!({ "index": index, "any_app": true });
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::INDEX_SYNC, params);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if let Err(e) = r {
                    toast(&ui, &problem(&e), CRITICAL);
                }
                refresh_soon(&ui);
            });
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_module_has_a_switch() {
        let mut config = Config::default();
        for m in MODULES {
            assert!(module_switch(&mut config, m.id).is_some(), "{} lässt sich nicht schalten", m.id);
        }
    }

    #[test]
    fn approvals_group_by_program_folder_and_revoke_what_the_runtime_listed() {
        let app = |name: &str, exe: &str, dir: Option<&str>| {
            let mut a = json!({"name": name, "exe": exe, "approved_ms": 1, "via": "consent"});
            if let Some(d) = dir {
                a["dir"] = json!(d);
            }
            a
        };
        let folders = vec![
            json!({"index": "a", "path": r"C:\Notizen", "apps": [
                app("Emberwick", r"C:\P\Emberwick\emberwick-app.exe", Some(r"C:\P\Emberwick")),
                app("tool", r"C:\T\tool.exe", None),
            ]}),
            json!({"index": "b", "path": r"D:\Mehr", "apps": [
                app("Emberwick", r"C:\P\Emberwick\emberwick.exe", Some(r"C:\p\emberwick")),
                app("tool", r"C:\T\other.exe", None),
            ]}),
        ];
        let rows = app_rows(&folders);
        assert_eq!(
            rows.len(),
            3,
            "one program per folder and name, else per program file"
        );

        let ember = &rows[0];
        assert_eq!(ember.name, "Emberwick");
        assert_eq!(ember.dir, r"C:\P\Emberwick");
        assert_eq!(
            ember.exe,
            "C:\\P\\Emberwick\\emberwick-app.exe\nC:\\P\\Emberwick\\emberwick.exe"
        );
        assert_eq!(ember.folders.row_count(), 2);
        let sent: Value = serde_json::from_str(&ember.folders.row_data(1).unwrap().app).unwrap();
        assert_eq!(
            sent,
            json!({"name": "Emberwick", "exe": r"C:\P\Emberwick\emberwick.exe", "dir": r"C:\p\emberwick"})
        );

        let tools: Vec<_> = rows[1..]
            .iter()
            .map(|r| (r.exe.to_string(), r.dir.to_string()))
            .collect();
        assert_eq!(
            tools,
            [
                (r"C:\T\other.exe".to_string(), String::new()),
                (r"C:\T\tool.exe".to_string(), String::new())
            ]
        );
    }
}
