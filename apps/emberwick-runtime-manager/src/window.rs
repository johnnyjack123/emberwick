//! The main window: the overview, a page per module, the local language model, models,
//! programs and info.
//!
//! What the runtime knows (state of the modules, approvals, indexes) comes over the pipe
//! every few seconds; what the manager does itself (switches and the embedding model in
//! the settings, downloads, uninstalling) works on the files its role allows.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emberwick_core::config::{Charset, Config, EmbedModelKind, IndexSpeed};
use emberwick_core::{app, error, files, info, tr, warn};
use emberwick_fluent::rows;
use emberwick_fluent::{instance, win};
use emberwick_models::modules::{MODULES, Module, pause_reason};
use emberwick_models::need::Tone;
use emberwick_speech::engine::{EngineKind, effective_config};
use emberwick_models::{Languages, Package, State, human_size, language_name};
use emberwick_runtime_client::Error;
use emberwick_runtime_client::protocol::{code, method};
use emberwick_runtime_client::wakeword::MicAccess;
use serde_json::{Value, json};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};

use crate::rpc::{Live, Rpc, Worker};
use crate::install::Target;
use crate::{
    IndexRow, IndexState, LanguageRow, ManagerState, ManagerWindow, ModelGroupRow, ModelsState,
    ModuleRow, ModulesState, Options, PackageRow, ProgramRow, ProgramsState, VoiceRow,
    VoicesState, WakeWordRow, WakeWordsState, format, pages,
};

mod about;
mod folders;
mod llm;
mod models;
mod programs;
mod record;
mod scans;
mod voices;
mod wake;

pub use llm::Demo as LlmDemo;

use scans::Scans;

/// Tags the window, so a second start finds it and hands it its `--page`.
fn property() -> String {
    format!("{}.RuntimeManager", app::APP_ID)
}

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
const REMOVING: i32 = 6;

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
    /// Only on the pages that show wake words or programs.
    wakeword: Option<Result<Value, Error>>,
}

struct Ctl {
    worker: Worker,
    demo: bool,
    config: Config,
    snapshot: Snapshot,
    modules: Rc<VecModel<ModuleRow>>,
    /// The heads of the groups on the page Models and their packages, in the order of
    /// `emberwick_models::groups::ORDER`.
    groups: Rc<VecModel<ModelGroupRow>>,
    group_rows: Vec<Rc<VecModel<PackageRow>>>,
    programs: Rc<VecModel<ProgramRow>>,
    notes: Rc<VecModel<IndexRow>>,
    photos: Rc<VecModel<IndexRow>>,
    wake_words: Rc<VecModel<WakeWordRow>>,
    voices: Rc<VecModel<VoiceRow>>,
    /// Running downloads, checks, installs and uninstalls, by package or module id; a
    /// module's download lists its packages as well, so their rows cancel it.
    jobs: HashMap<String, Arc<AtomicBool>>,
    /// Progress of a module's install or uninstall: fraction and text.
    module_progress: HashMap<String, (f32, String)>,
    /// Module jobs that uninstall rather than install.
    uninstalling: HashSet<String>,
    /// Files that failed verification, fetched again by the next download.
    bad: HashMap<&'static str, Vec<String>>,
    refresh_timer: Timer,
    /// A typed idle time is written once the typing stops.
    idle_timer: Timer,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
    static TOAST_TIMER: Timer = Timer::default();
    /// Where the link of the open confirmation leads.
    static DIALOG_LINK: RefCell<Option<String>> = const { RefCell::new(None) };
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
    let property = property();
    let mutex = format!("Local\\{property}");
    let _instance = if options.offscreen || options.demo {
        None
    } else {
        match instance::acquire(&mutex) {
            Some(i) => Some(i),
            None => {
                // The open window shows the page asked for once it has the focus.
                if let Some(page) = options.page {
                    instance::request_page(&property, page);
                }
                if options.record {
                    instance::request(&property, RECORD, 1);
                }
                if let Some(target) = options.install {
                    instance::request(&property, INSTALL, target.code());
                }
                instance::activate_existing(&property, true);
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
    let state = ui.global::<ManagerState>();
    state.set_app_name(app::RUNTIME_DISPLAY_NAME.into());
    state.set_screen_search(app::SCREEN_SEARCH.get().into());
    state.set_page_overview(pages::OVERVIEW);
    state.set_page_notes(pages::module("index").unwrap_or_default());
    state.set_page_llm(pages::LLM);
    state.set_page_models(pages::MODELS);
    state.set_page_programs(pages::PROGRAMS);
    state.set_page_info(pages::INFO);

    let rpc: Box<dyn Rpc> = if options.demo {
        Box::new(crate::demo::Runtime::new(options.demo_mic.as_deref().unwrap_or("allowed")))
    } else {
        Box::new(Live::default())
    };
    let modules = Rc::new(VecModel::<ModuleRow>::default());
    ui.global::<ModulesState>()
        .set_modules(ModelRc::from(modules.clone()));
    let (groups, group_rows) = models::group_models();
    ui.global::<ModelsState>()
        .set_groups(ModelRc::from(groups.clone()));
    // Refreshed in place every few seconds: see `emberwick_fluent::rows::update`.
    let programs = Rc::new(VecModel::<ProgramRow>::default());
    let notes = Rc::new(VecModel::<IndexRow>::default());
    let photos = Rc::new(VecModel::<IndexRow>::default());
    ui.global::<ProgramsState>()
        .set_programs(ModelRc::from(programs.clone()));
    let index = ui.global::<IndexState>();
    index.set_notes(ModelRc::from(notes.clone()));
    index.set_photos(ModelRc::from(photos.clone()));
    let wake_words = Rc::new(VecModel::<WakeWordRow>::default());
    ui.global::<WakeWordsState>().set_phrases(ModelRc::from(wake_words.clone()));
    let voices = Rc::new(VecModel::<VoiceRow>::default());
    ui.global::<VoicesState>()
        .set_voices(ModelRc::from(voices.clone()));
    let module_state = ui.global::<ModulesState>();
    let charsets: Vec<SharedString> = Charset::ALL.iter().map(|c| c.label().into()).collect();
    module_state.set_charsets(ModelRc::new(VecModel::from(charsets)));
    let speeds: Vec<SharedString> = IndexSpeed::ALL.iter().map(|s| s.label().into()).collect();
    module_state.set_speeds(ModelRc::new(VecModel::from(speeds)));
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            worker: Worker::spawn(rpc),
            demo: options.demo,
            config,
            snapshot: Snapshot::default(),
            modules,
            groups,
            group_rows,
            programs,
            notes,
            photos,
            wake_words,
            voices,
            jobs: HashMap::new(),
            module_progress: HashMap::new(),
            uninstalling: HashSet::new(),
            bad: HashMap::new(),
            refresh_timer: Timer::default(),
            idle_timer: Timer::default(),
        })
    });
    wire(&ui);
    wake::init(&ui);
    // The demo never asks Foundry; without `--demo-llm` it shows the model as missing.
    let llm_demo = options
        .demo
        .then(|| options.demo_llm.clone().unwrap_or(LlmDemo::State(emberwick_models::foundry::Local::NotInstalled)));
    llm::init(&ui, llm_demo);
    // The demo's window records from a made-up voice and fakes Windows' switches.
    let demo_mic = options.demo.then(|| match options.demo_mic.as_deref() {
        Some("blocked") => MicAccess::Blocked(emberwick_core::privacy::Blocker::DesktopApps.message()),
        Some("ask") => MicAccess::Ask,
        _ => MicAccess::Allowed,
    });
    record::init(&ui, options.demo, demo_mic);
    if let Some(page) = options.page {
        ui.global::<ManagerState>().set_page(page);
        update_notice(&ui);
    }
    if options.record {
        record::open_new(&ui);
    }
    show_local(&ui);
    // The first frame shows the modules from the settings; the runtime's answer follows.
    show_remote(&ui);
    about::show_info(&ui);
    page_shown(&ui);
    refresh(&ui);
    if let Some(target) = options.install {
        models::install_target(&ui, target);
    }
    if let Some(group) = options.group.as_deref().filter(|_| options.demo) {
        ui.global::<ModelsState>().set_focus(group.into());
    }

    let offscreen = options.offscreen;
    let dark = win::is_dark(theme);
    crate::when_native(&ui, move |ui, hwnd| {
        win::style_title_bar(hwnd, dark);
        if !offscreen {
            instance::mark(hwnd, &property);
            follow_page_requests(ui, property);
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
    state.on_page_changed(move |page| {
        if let Some(ui) = w.upgrade() {
            if pages::module_at(page) != Some("wakeword") {
                record::page_hidden(&ui);
            }
            update_notice(&ui);
            show_local(&ui);
            page_shown(&ui);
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
    let w = ui.as_weak();
    state.on_dialog_link_clicked(move |_| {
        if let Some(ui) = w.upgrade()
            && let Some(url) = DIALOG_LINK.with(|l| l.borrow().clone())
        {
            models::open_link(&ui, &url);
        }
    });
    let w = ui.as_weak();
    state.on_open_microphone_settings(move || {
        if !emberwick_ui::clipboard::open_microphone_settings()
            && let Some(ui) = w.upgrade()
        {
            toast(
                &ui,
                tr!(
                    "Die Windows-Einstellungen lassen sich nicht öffnen. Du findest es unter Datenschutz und Sicherheit › Mikrofon.",
                    "Can't open Windows Settings. You'll find it under Privacy & security › Microphone."
                ),
                CAUTION,
            );
        }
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
    let w = ui.as_weak();
    modules.on_set_idle(move |id, text| {
        if let Some(ui) = w.upgrade()
            && let Some(seconds) = idle_seconds(&text)
        {
            set_idle_soon(&ui, &id, seconds);
        }
    });
    let w = ui.as_weak();
    modules.on_set_charset(move |i| {
        if let Some(ui) = w.upgrade() {
            set_charset(&ui, i);
        }
    });
    let w = ui.as_weak();
    modules.on_set_speed(move |i| {
        if let Some(ui) = w.upgrade() {
            set_speed(&ui, i);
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
    models.on_remove(move |id| {
        if let Some(ui) = w.upgrade() {
            models::ask_remove(&ui, &id);
        }
    });
    let w = ui.as_weak();
    models.on_open_terms(move |id| {
        if let Some(t) = Package::by_id(&id).and_then(|p| p.terms.as_ref())
            && let Some(ui) = w.upgrade()
        {
            models::open_link(&ui, t.url);
        }
    });
    let w = ui.as_weak();
    models.on_open_source(move |id| {
        if let Some(p) = Package::by_id(&id)
            && let Some(ui) = w.upgrade()
        {
            models::open_link(&ui, p.source_url);
        }
    });
    let w = ui.as_weak();
    models.on_open_folder(move |id| {
        if let Some(ui) = w.upgrade() {
            models::open_folder(&ui, &id);
        }
    });
    let w = ui.as_weak();
    models.on_rescan(move || {
        if let Some(ui) = w.upgrade() {
            show_local(&ui);
            show_remote(&ui);
        }
    });

    let w = ui.as_weak();
    ui.global::<ProgramsState>().on_revoke(move |index, app| {
        if let Some(ui) = w.upgrade() {
            ask_revoke(&ui, &index, &app);
        }
    });
    let index = ui.global::<IndexState>();
    let w = ui.as_weak();
    index.on_sync(move |index| {
        if let Some(ui) = w.upgrade() {
            sync(&ui, &index);
        }
    });
    let w = ui.as_weak();
    index.on_sync_all(move |kind| {
        if let Some(ui) = w.upgrade() {
            folders::sync_all(&ui, &kind);
        }
    });
    voices::wire(ui);
    about::wire(ui);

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
        "install" => models::install(ui, arg),
        "download" => models::download_package(ui, arg),
        "remove" => models::remove(ui, arg),
        "llm-setup" => llm::setup(ui),
        "llm-remove" => llm::remove(ui),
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
    confirm_with_link(ui, title, text, button, action, None);
}

/// [`confirm`] with a link under the text: its label and where it leads.
fn confirm_with_link(
    ui: &ManagerWindow,
    title: &str,
    text: &str,
    button: &str,
    action: &str,
    link: Option<(&str, String)>,
) {
    let state = ui.global::<ManagerState>();
    state.set_dialog_title(title.into());
    state.set_dialog_text(text.into());
    state.set_dialog_confirm(button.into());
    state.set_dialog_action(action.into());
    state.set_dialog_link(link.as_ref().map(|(label, _)| *label).unwrap_or_default().into());
    DIALOG_LINK.with(|l| *l.borrow_mut() = link.map(|(_, url)| url));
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

/// The page shows folders or programs, which only the runtime's own window may see.
fn shows_approvals(page: i32) -> bool {
    page == pages::PROGRAMS || matches!(pages::module_at(page), Some("index" | "photos" | "wakeword"))
}

/// Problems with the connection on every page; missing rights on the pages that need them.
fn update_notice(ui: &ManagerWindow) {
    let state = ui.global::<ManagerState>();
    let page = state.get_page();
    let approvals_page = shows_approvals(page);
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
        if approvals_page && (is_not_manager(&c.snapshot.approvals) || is_not_manager(&c.snapshot.wakeword)) {
            return (
                tr!(
                    "Dieses Fenster wurde nicht aus dem Programmordner von {runtime} gestartet, deshalb zeigt die Laufzeit ihm keine Freigaben und Ordner.",
                    "This window wasn't started from the {runtime} program folder, so the runtime doesn't show it approvals and folders.",
                    runtime = app::RUNTIME_DISPLAY_NAME
                ),
                2,
            );
        }
        if approvals_page
            && let Some(Err(e)) = &c.snapshot.approvals
        {
            return (problem(e), 2);
        }
        if wake::wanted_on(page)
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
                // Foundry Local is no part of the runtime; it is asked on its own.
                if matches!(ui.global::<ManagerState>().get_page(), pages::LLM | pages::OVERVIEW) {
                    llm::poll(&ui);
                }
                with(|c| {
                    let running = status.is_ok();
                    c.snapshot.status = Some(status);
                    c.snapshot.approvals = approvals;
                    // Pages without wake words keep the last list for the counts.
                    if wakeword.is_some() || !running {
                        c.snapshot.wakeword = wakeword;
                    }
                });
                show_remote(&ui);
            });
        })
    });
}

/// A page became visible: what it needs once, not on every refresh.
fn page_shown(ui: &ManagerWindow) {
    let page = ui.global::<ManagerState>().get_page();
    match pages::module_at(page) {
        Some("tts") => voices::load(ui),
        Some("wakeword") => wake::load_days(ui),
        _ => {}
    }
    if matches!(page, pages::MODELS | pages::LLM | pages::OVERVIEW) {
        llm::page_shown(ui);
    }
    if matches!(page, pages::LLM | pages::OVERVIEW) {
        llm::poll(ui);
    }
}

/// What a second start with `--install` or `--record` leaves on the window
/// (`instance::request`).
const INSTALL: &str = "Install";
const RECORD: &str = "Record";

/// A second start with `--page`, `--install` or `--record` leaves it on our window; it is
/// taken when the window gets the focus.
fn follow_page_requests(ui: &ManagerWindow, property: String) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_, event| {
        if matches!(event, winit::event::WindowEvent::Focused(true))
            && let Some(ui) = weak.upgrade()
            && let Some(hwnd) = win::hwnd(ui.window())
        {
            if let Some(page) = instance::take_requested_page(hwnd, &property)
                && (pages::OVERVIEW..=pages::INFO).contains(&page)
            {
                ui.global::<ManagerState>().invoke_go(page);
            }
            if instance::take_request(hwnd, &property, RECORD).is_some() {
                record::open_new(&ui);
            }
            if let Some(target) = instance::take_request(hwnd, &property, INSTALL).and_then(Target::from_code) {
                models::install_target(&ui, target);
            }
        }
        EventResult::Propagate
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
    let models = ui.global::<ModelsState>();
    let scans = Scans::new(emberwick_core::paths::models_dir());
    with(|c| {
        c.config = Config::load().config;
        models.set_embed_model(match c.config.runtime.embed.model {
            EmbedModelKind::Gemma => 0,
            EmbedModelKind::E5 => 1,
        });
        let followed = c.followed();
        models::show(ui, c, &followed, &scans);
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
        let modules = ui.global::<ModulesState>();
        modules.set_languages(stt_languages(&followed).into());
        let position = |i: Option<usize>| i.unwrap_or(0) as i32;
        modules.set_charset(position(Charset::ALL.iter().position(|x| *x == c.config.ocr.charset)));
        modules.set_speed(position(
            IndexSpeed::ALL.iter().position(|x| *x == c.config.runtime.index.speed),
        ));
    });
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

/// What the runtime reported: modules, approvals, wake words, folders.
fn show_remote(ui: &ManagerWindow) {
    update_notice(ui);
    ui.global::<ModulesState>()
        .set_switch_label(Module::switch_label().into());
    let scans = Scans::new(emberwick_core::paths::models_dir());
    let syncing = with(|c| {
        let status = c.snapshot.status.as_ref().and_then(|r| r.as_ref().ok());
        let folders: Vec<Value> = c
            .snapshot
            .approvals
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|v| v["folders"].as_array().cloned())
            .unwrap_or_default();
        let phrases = c.snapshot.wakeword.as_ref().and_then(|r| r.as_ref().ok());
        let used = programs::users(status);
        let module_rows: Vec<ModuleRow> = pages::MODULE_ORDER
            .iter()
            .filter_map(|id| Module::by_id(id))
            .map(|m| {
                let seen = Seen { status: status.map(|s| &s["modules"][m.id]), folders: &folders, phrases, used: &used };
                module_row(m, &seen, &scans, c)
            })
            .collect();
        rows::update_eq(&c.modules, module_rows);

        let approvals_known = matches!(c.snapshot.approvals, Some(Ok(_)));
        rows::update(&c.programs, programs::rows(&folders, phrases, &used), programs::same);
        ui.global::<ProgramsState>().set_loaded(approvals_known);
        let syncing = folders::show(&c.notes, &c.photos, &folders);
        ui.global::<IndexState>().set_loaded(approvals_known);
        wake::show(ui, &c.wake_words, c.snapshot.wakeword.as_ref());
        let mic = wake_microphone(status.map(|s| &s["modules"]["wakeword"]), c.demo);
        about::show_overview(ui, c.snapshot.status.as_ref(), &scans, &c.config, mic.as_ref());
        syncing
    })
    .unwrap_or(false);
    record::phrases_changed(ui);
    wake::ask_days(ui);
    schedule_refresh(ui, syncing);
}

/// Whether Windows lets the runtime open the microphone for the wake word: as it reports,
/// else as this window reads the switches for it (the runtime is not running, or it
/// listens to a test source). The demo reads nothing of this machine.
fn wake_microphone(status: Option<&Value>, demo: bool) -> Option<MicAccess> {
    status
        .and_then(|s| emberwick_runtime_client::wakeword::microphone(&s["listening"]))
        .or_else(|| {
            (!demo).then(|| {
                let subject = emberwick_core::privacy::Subject::emberwick();
                emberwick_core::privacy::microphone_for(&subject).into()
            })
        })
}

/// The microphone line of the wake word's page: state, tone, what it means and whether
/// the button into Windows' settings shows.
fn microphone_row(mic: Option<&MicAccess>) -> (String, i32, String, bool) {
    match mic {
        None => (String::new(), NEUTRAL, String::new(), false),
        Some(MicAccess::Allowed) => (
            tr!("Von Windows erlaubt", "Allowed by Windows").into(),
            GOOD,
            tr!(
                "Solange ein Programm zuhört, ist das Mikrofon offen und Windows zeigt sein Symbol in der Taskleiste. Zugehört wird nur bei entsperrtem Bildschirm.",
                "While a program listens, the microphone is open and Windows shows its icon in the taskbar. It only listens while the screen is unlocked."
            )
            .into(),
            false,
        ),
        Some(MicAccess::Ask) => (
            tr!("Windows fragt beim ersten Mal", "Windows asks the first time").into(),
            NEUTRAL,
            tr!(
                "Hört zum ersten Mal ein Programm zu, fragt Windows, ob {app} das Mikrofon nutzen darf. Danach ist das Mikrofon offen, solange ein Programm zuhört.",
                "When a program listens for the first time, Windows asks whether {app} may use the microphone. After that the microphone is open while a program listens.",
                app = app::DISPLAY_NAME
            ),
            false,
        ),
        Some(MicAccess::Blocked(why)) => (tr!("Gesperrt", "Blocked").into(), CAUTION, why.clone(), true),
    }
}

fn glyph(id: &str) -> &'static str {
    Module::by_id(id).map_or("\u{E721}", Module::glyph)
}

/// What an approval lets a program read; approvals from before photos are for notes.
fn approval_content(a: &Value) -> Vec<String> {
    match a["content"].as_array() {
        Some(list) => list.iter().filter_map(|c| c.as_str().map(str::to_string)).collect(),
        None => vec!["notes".into()],
    }
}

/// What the runtime reported about one module and the approvals around it.
struct Seen<'a> {
    /// `runtime.status` of the module; `None` while the runtime does not answer.
    status: Option<&'a Value>,
    folders: &'a [Value],
    /// `runtime.wakeword.list`, if it was asked for.
    phrases: Option<&'a Value>,
    /// The programs that called modules since the runtime started.
    used: &'a [&'a Value],
}

impl Seen<'_> {
    /// The programs approved for a folder with `content` ("notes" or "photos").
    fn readers(&self, content: Option<&str>) -> Vec<&Value> {
        self.folders
            .iter()
            .flat_map(|f| f["apps"].as_array().into_iter().flatten())
            .filter(|a| content.is_none_or(|c| approval_content(a).iter().any(|x| x == c)))
            .collect()
    }

    /// The programs a wake word is shared with; `None` while the list is unknown.
    fn listeners(&self) -> Option<Vec<&Value>> {
        let phrases = self.phrases?["phrases"].as_array()?;
        Some(
            phrases
                .iter()
                .flat_map(|p| p["apps"].as_array().into_iter().flatten())
                .collect(),
        )
    }
}

/// How many programs may use a module that needs an approval; `None` when unknown.
fn approved_programs(m: &Module, seen: &Seen) -> Option<usize> {
    let apps = match m.id {
        "index" => seen.readers(Some("notes")),
        "photos" => seen.readers(Some("photos")),
        "wakeword" => seen.listeners()?,
        _ => return None,
    };
    let mut keys: Vec<String> = apps.iter().map(|a| programs::key(a)).collect();
    keys.sort();
    keys.dedup();
    Some(keys.len())
}

/// Who uses a module: the programs that called it since the runtime started, "(verbunden)"
/// while connected; then those approved for it (folders, wake words), which may call it
/// any time. Screen search and the assistant load the text and speech models themselves
/// and never show up as callers; the embedding model works for those reading notes.
fn users(m: &Module, seen: &Seen) -> Vec<String> {
    let name = |a: &Value| format::app_name(a["name"].as_str().unwrap_or_default());
    let mut out: Vec<String> = seen
        .used
        .iter()
        .filter(|p| p["modules"].as_array().is_some_and(|l| l.iter().any(|x| x == m.id)))
        .map(|p| {
            if p["connected"] == true {
                tr!("{name} (verbunden)", "{name} (connected)", name = name(p))
            } else {
                name(p)
            }
        })
        .collect();
    let approved = match m.id {
        "embed" => seen.readers(Some("notes")),
        "photos" => seen.readers(Some("photos")),
        "index" => seen.readers(None),
        "wakeword" => seen.listeners().unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut own: Vec<String> = match m.id {
        "ocr" => vec![app::SCREEN_SEARCH.get().into(), app::ASSISTANT.get().into()],
        "stt" => vec![app::ASSISTANT.get().into()],
        _ => Vec::new(),
    };
    let mut rest: Vec<String> = approved.into_iter().map(name).chain(own.drain(..)).collect();
    rest.sort();
    for n in rest {
        // "Emberwick (verbunden)" already names Emberwick.
        if !out.iter().any(|o| *o == n || o.starts_with(&format!("{n} ("))) {
            out.push(n);
        }
    }
    out
}

/// Who called the language model through the runtime since it started, as [`users`]
/// says it for the other modules.
fn llm_callers(c: &Ctl) -> Vec<String> {
    let status = c.snapshot.status.as_ref().and_then(|r| r.as_ref().ok());
    let used = programs::users(status);
    let seen = Seen { status: status.map(|s| &s["modules"][llm::ID]), folders: &[], phrases: None, used: &used };
    Module::by_id(llm::ID).map(|m| users(m, &seen)).unwrap_or_default()
}

/// The models of a module with these settings and whether they are there, one per line:
/// "Parakeet TDT 0.6B v3 (int8) · installiert · 662 MB".
fn model_text(m: &Module, config: &Config, scans: &Scans, index_bytes: u64) -> String {
    if m.id == "index" {
        let mut text = tr!(
            "Kein eigenes: sucht nach Stichworten und mit den Einbettungen nach Bedeutung",
            "None of its own: searches by keyword, and by meaning with the embeddings"
        )
        .to_string();
        if index_bytes > 0 {
            text.push_str(&tr!(
                " · Suchdaten {size}",
                " · search data {size}",
                size = human_size(index_bytes)
            ));
        }
        return text;
    }
    let mut ids = (m.required)(config);
    ids.extend((m.optional)(config));
    let mut lines: Vec<String> = ids
        .iter()
        .filter_map(|id| Package::by_id(id))
        .filter(|p| offered(p))
        .map(|p| {
            let full = p.name.get();
            let name = full.split_once(": ").map_or(full, |(_, n)| n);
            // A package another module brings along says whose it is.
            let owner = MODULES
                .iter()
                .find(|o| o.id != m.id && o.packages.contains(&p.id))
                .map(|o| tr!(" (aus der {module})", " (from {module})", module = o.name()))
                .unwrap_or_default();
            let scan = scans.of(p);
            let state = match scan.state {
                State::Complete => tr!(
                    "installiert · {size}",
                    "installed · {size}",
                    size = human_size(scan.present)
                ),
                State::Incomplete => tr!("unvollständig", "incomplete").to_string(),
                State::Missing => tr!(
                    "fehlt · {size}",
                    "missing · {size}",
                    size = human_size(p.total_size())
                ),
            };
            format!("{name}{owner} · {state}")
        })
        .collect();
    // Nothing is required: say which voices speak without the own ones.
    if m.id == "tts" {
        lines.push(if lines.is_empty() {
            tr!(
                "Stimmen von Windows; eigene Stimmen je Sprache unter „Modelle“",
                "Windows voices; own voices per language on the Models page"
            )
            .to_string()
        } else {
            tr!(
                "Ohne eigene Stimme: die Stimmen von Windows",
                "Without an own voice: the Windows voices"
            )
            .to_string()
        });
    }
    lines.join("\n")
}


/// The one main state of a module, its tone and what it means; the first that applies in
/// the order of `docs/ui-plan.md` (5.2).
fn main_state(m: &Module, seen: &Seen, missing: &[&'static Package], scans: &Scans, c: &Ctl) -> (String, i32, String) {
    let s = seen.status;
    let state = s.and_then(|s| s["state"].as_str()).unwrap_or_default();
    let enabled = s
        .and_then(|s| s["enabled"].as_bool())
        .unwrap_or_else(|| m.enabled(&c.config));
    if c.jobs.contains_key(m.id) {
        if c.uninstalling.contains(m.id) {
            return (tr!("Wird deinstalliert …", "Uninstalling…").into(), ACCENT, String::new());
        }
        let percent = c.module_progress.get(m.id).map_or(0.0, |(f, _)| *f) * 100.0;
        return (
            tr!(
                "Wird heruntergeladen … {n} %",
                "Downloading… {n}%",
                n = percent.round() as u32
            ),
            ACCENT,
            String::new(),
        );
    }
    if !missing.is_empty() {
        let size: u64 = missing
            .iter()
            .map(|p| p.incomplete_files(scans.dir()).iter().map(|f| f.size).sum::<u64>())
            .sum();
        // Part of it on the disk, a file or a whole package: the rest completes it.
        let partly = (m.required)(&c.followed())
            .into_iter()
            .filter_map(Package::by_id)
            .any(|p| scans.of(p).state != State::Missing);
        if partly {
            return (
                tr!("Unvollständig", "Incomplete").into(),
                CAUTION,
                tr!(
                    "Es fehlen Dateien ({size}); „Installieren“ ergänzt sie.",
                    "Files are missing ({size}); \"Install\" completes them.",
                    size = human_size(size)
                ),
            );
        }
        return (
            tr!("Nicht installiert", "Not installed").into(),
            CAUTION,
            tr!(
                "Die Modelle fehlen ({size}).",
                "The models are missing ({size}).",
                size = human_size(size)
            ),
        );
    }
    if !enabled {
        return (tr!("Ausgeschaltet", "Turned off").into(), NEUTRAL, String::new());
    }
    if m.id == "wakeword"
        && let Some(l) = s.map(|s| &s["listening"])
        && (l["reason"] == "microphone_denied" || l["microphone"]["access"] == "blocked")
    {
        let why = l["message"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map_or_else(
                || {
                    tr!(
                        "Erlauben lässt es sich in den Windows-Einstellungen unter Datenschutz und Sicherheit › Mikrofon.",
                        "You can allow it in Windows Settings under Privacy & security › Microphone."
                    )
                    .to_string()
                },
                str::to_string,
            );
        return (
            tr!("Mikrofon von Windows gesperrt", "Microphone blocked by Windows").into(),
            CAUTION,
            why,
        );
    }
    match state {
        "unavailable" => {
            let why = s
                .and_then(|s| s["problem"].as_str())
                .unwrap_or_default()
                .to_string();
            return (tr!("Nicht verfügbar", "Unavailable").into(), CAUTION, why);
        }
        "loading" => return (tr!("Wird geladen …", "Loading…").into(), ACCENT, String::new()),
        _ => {}
    }
    if m.id == "wakeword"
        && let Some(l) = s.map(|s| &s["listening"])
    {
        match l["state"].as_str() {
            Some("listening") => {
                let n = l["subscriptions"].as_u64().unwrap_or(0);
                let help = if n == 1 {
                    tr!("Für 1 Programm", "For 1 program").to_string()
                } else {
                    tr!("Für {n} Programme", "For {n} programs", n = n)
                };
                return (tr!("Hört zu", "Listening").into(), GOOD, help);
            }
            Some("paused") => {
                let why = pause_reason(l["reason"].as_str().unwrap_or_default());
                return (
                    tr!("Pausiert: {why}", "Paused: {why}", why = why),
                    NEUTRAL,
                    String::new(),
                );
            }
            Some("error") => {
                let why = l["message"].as_str().unwrap_or_default().to_string();
                return (tr!("Fehler beim Zuhören", "Listening failed").into(), CRITICAL, why);
            }
            _ => {}
        }
    }
    if matches!(m.id, "index" | "photos") {
        let content = if m.id == "index" { "notes" } else { "photos" };
        let syncing: Vec<&Value> = seen
            .folders
            .iter()
            .filter(|f| matches!(f["state"].as_str(), Some("syncing" | "queued")))
            .filter(|f| {
                f["apps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|a| approval_content(a).iter().any(|x| x == content))
            })
            .collect();
        if !syncing.is_empty() {
            let n = |k: &str| syncing.iter().filter_map(|f| f["sync"][k].as_u64()).sum::<u64>();
            let text = if n("total") > 0 {
                tr!(
                    "Gleicht ab: {done} von {total}",
                    "Syncing: {done} of {total}",
                    done = format::count(n("done")),
                    total = format::count(n("total"))
                )
            } else {
                tr!("Gleicht ab …", "Syncing…").to_string()
            };
            return (text, ACCENT, String::new());
        }
    }
    if state == "loaded" {
        return (
            tr!("Aktiv · im Arbeitsspeicher", "Active · in memory").into(),
            GOOD,
            String::new(),
        );
    }
    (
        tr!("Bereit", "Ready").into(),
        GOOD,
        tr!(
            "Wird geladen, sobald ein Programm es braucht.",
            "Loads as soon as a program needs it."
        )
        .into(),
    )
}

/// What uninstalling a module deletes, on its page and in the question before.
fn uninstall_text(m: &Module) -> String {
    match m.id {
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
        "photos" => tr!(
            "Das Modell der Fotosuche und seine Schlagwörter werden gelöscht. Deine Fotos und die Freigaben bleiben; gefunden wird nach Inhalt erst wieder, wenn das Modell neu geladen ist.",
            "The photo search model and its tags are deleted. Your photos and the approvals stay; searching by what photos show works again once the model is downloaded."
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
        _ => tr!(
            "Die Modelle und Daten des Moduls werden gelöscht.",
            "The module's models and data are deleted."
        )
        .to_string(),
    }
}

/// What the idle time keeps in memory, under the field.
fn idle_help(m: &Module) -> String {
    match m.id {
        "ocr" => tr!(
            "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 150 MB).",
            "How long the model stays in memory without a request (about 150 MB)."
        ),
        "stt" => tr!(
            "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 750 MB).",
            "How long the model stays in memory without a request (about 750 MB)."
        ),
        "embed" => tr!(
            "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 230 MB).",
            "How long the model stays in memory without a request (about 230 MB)."
        ),
        "index" => tr!(
            "So lange ohne Anfrage bleiben die Suchdaten im Arbeitsspeicher.",
            "How long the search data stays in memory without a request."
        ),
        "photos" => tr!(
            "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 300 MB beim Suchen).",
            "How long the model stays in memory without a request (about 300 MB while searching)."
        ),
        "tts" => tr!(
            "So lange nach dem Vorlesen bleibt die Sprachausgabe im Arbeitsspeicher: mit den eigenen Stimmen rund 250 MB für eine Sprache, rund 400 MB für beide; mit denen von Windows rund 20 MB.",
            "How long speech output stays in memory after reading aloud: with the own voices about 250 MB for one language, about 400 MB for both; with the Windows voices about 20 MB."
        ),
        "wakeword" => tr!(
            "So lange, nachdem das letzte Programm aufgehört hat zuzuhören, bleiben die Modelle im Arbeitsspeicher (rund 5 MB).",
            "How long the models stay in memory after the last program stopped listening (about 5 MB)."
        ),
        llm::ID => llm::idle_help(),
        _ => "",
    }
    .to_string()
}

fn module_row(m: &Module, seen: &Seen, scans: &Scans, c: &Ctl) -> ModuleRow {
    // The runtime reads the same settings; what it reports is what holds.
    let enabled = seen
        .status
        .and_then(|s| s["enabled"].as_bool())
        .unwrap_or_else(|| m.enabled(&c.config));
    let followed = c.followed();
    let missing = scans.missing(m, &followed);
    let installed = missing.is_empty();
    let present: u64 = m
        .packages
        .iter()
        .filter_map(|id| Package::by_id(id))
        .map(|p| scans.of(p).present)
        .sum();
    let index_bytes: u64 = if m.id == "index" {
        seen.folders.iter().filter_map(|f| f["db_bytes"].as_u64()).sum()
    } else {
        0
    };
    let (status, tone, status_help) = main_state(m, seen, &missing, scans, c);
    let plan = emberwick_models::groups::install_plan(m, &followed, scans);
    let plan_size = emberwick_models::groups::plan_size(&plan, scans);
    let busy = c.jobs.contains_key(m.id);
    let (progress, progress_text) = c.module_progress.get(m.id).cloned().unwrap_or_default();
    let mic = if m.id == "wakeword" {
        microphone_row(wake_microphone(seen.status, c.demo).as_ref())
    } else {
        microphone_row(None)
    };
    ModuleRow {
        id: m.id.into(),
        name: m.name().into(),
        description: m.description().into(),
        glyph: glyph(m.id).into(),
        status: status.into(),
        tone,
        status_help: status_help.into(),
        model: model_text(m, &followed, scans, index_bytes).into(),
        access: m.access.label(approved_programs(m, seen)).into(),
        access_help: m.access.help().into(),
        users: users(m, seen).join(", ").into(),
        mic: mic.0.into(),
        mic_tone: mic.1,
        mic_help: mic.2.into(),
        mic_blocked: mic.3,
        installed,
        enabled,
        switch_help: m.switch_help().into(),
        downloadable: !installed && !plan.is_empty(),
        install_text: tr!(
            "Installieren … ({size})",
            "Install… ({size})",
            size = human_size(plan_size)
        )
        .into(),
        removable: present > 0 || (m.id == "index" && (!seen.folders.is_empty() || index_bytes > 0)),
        uninstall_text: uninstall_text(m).into(),
        busy,
        progress,
        progress_text: progress_text.into(),
        idle_s: m.idle_unload(&c.config).as_secs() as i32,
        idle_help: idle_help(m).into(),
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
        llm::ID => &mut r.llm.enabled,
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

fn module_idle<'a>(config: &'a mut Config, id: &str) -> Option<&'a mut u32> {
    let r = &mut config.runtime;
    Some(match id {
        "ocr" => &mut r.ocr.idle_s,
        "stt" => &mut r.stt.idle_s,
        "embed" => &mut r.embed.idle_s,
        "index" => &mut r.index.idle_s,
        "tts" => &mut r.tts.idle_s,
        "wakeword" => &mut r.wakeword.idle_s,
        "photos" => &mut r.photos.idle_s,
        llm::ID => &mut r.llm.idle_s,
        _ => return None,
    })
}

/// The seconds a typed text stands for, if it is one the runtime takes.
fn idle_seconds(text: &str) -> Option<u32> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|s| (emberwick_models::modules::MIN_IDLE_S..=86_400).contains(s))
}

/// Writes a typed idle time once the typing stops; every key would rewrite the file.
fn set_idle_soon(ui: &ManagerWindow, id: &str, seconds: u32) {
    let id = id.to_string();
    let weak = ui.as_weak();
    with(|c| {
        c.idle_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(700),
            move || {
                if let Some(ui) = weak.upgrade() {
                    change_setting(&ui, |c| {
                        if let Some(idle) = module_idle(c, &id) {
                            *idle = seconds;
                        }
                    });
                }
            },
        )
    });
}

fn set_charset(ui: &ManagerWindow, index: i32) {
    let Some(charset) = usize::try_from(index).ok().and_then(|i| Charset::ALL.get(i)) else {
        return;
    };
    change_setting(ui, |c| c.ocr.charset = *charset);
}

fn set_speed(ui: &ManagerWindow, index: i32) {
    let Some(speed) = usize::try_from(index).ok().and_then(|i| IndexSpeed::ALL.get(i)) else {
        return;
    };
    change_setting(ui, |c| c.runtime.index.speed = *speed);
}

/// A setting of a module page: written at once, the runtime reads it on its next request.
fn change_setting(ui: &ManagerWindow, change: impl FnOnce(&mut Config)) {
    if demo_only(ui) {
        return;
    }
    match change_config(change) {
        Ok(config) => {
            info!("Einstellung einer Modulseite geändert");
            with(|c| c.config = config);
            show_local(ui);
            show_remote(ui);
        }
        Err(e) => toast(ui, &e, CRITICAL),
    }
}

/// Which of the chosen languages speech recognition understands.
fn stt_languages(config: &Config) -> String {
    let Some(stt) = Package::by_id(match config.speech.engine {
        emberwick_core::config::SpeechEngineKind::Parakeet => "parakeet",
        emberwick_core::config::SpeechEngineKind::Whisper => "whisper",
    }) else {
        return String::new();
    };
    let covered: Vec<String> = emberwick_models::TTS_LANGUAGES
        .iter()
        .filter(|l| config.runtime.speaks(l) && stt.languages.covers(l))
        .map(|l| language_name(l))
        .collect();
    if covered.is_empty() {
        return tr!(
            "Versteht {all}.",
            "Understands {all}.",
            all = stt.languages.describe()
        );
    }
    tr!(
        "Versteht {all}, von deinen Sprachen {langs}.",
        "Understands {all}; of your languages, {langs}.",
        all = stt.languages.describe(),
        langs = covered.join(", ")
    )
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
        c.uninstalling.remove(id);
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
        for rows in &c.group_rows {
            for i in 0..rows.row_count() {
                if let Some(mut row) = rows.row_data(i)
                    && row.id == id
                {
                    update(&mut row);
                    rows.set_row_data(i, row);
                    return;
                }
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

/// "Installieren …" on the overview or a module page: the page Models at the module's
/// group, with the confirmation (`docs/ui-plan.md`, 7.6).
fn ask_install(ui: &ManagerWindow, id: &str) {
    models::install_target(ui, Target::Module(id_of(id)));
}

/// The module id as the manifest spells it, for a target that outlives the string.
fn id_of(id: &str) -> &'static str {
    Module::by_id(id).map_or("", |m| m.id)
}

/// Downloads `packages` one after another; `module` shows the progress on its card.
fn download(ui: &ManagerWindow, packages: &[&'static Package], module: Option<&'static str>) {
    if demo_only(ui) || packages.is_empty() {
        return;
    }
    let job = module.unwrap_or(packages[0].id);
    // Everything the download writes, requirements included: a file already on its way with
    // another download is not fetched twice at once.
    let mut ids: Vec<&'static str> = packages.iter().flat_map(|p| p.with_requirements()).map(|p| p.id).collect();
    ids.sort_unstable();
    ids.dedup();
    if with(|c| ids.iter().any(|id| c.jobs.contains_key(*id))).unwrap_or(true) {
        return;
    }
    let Some(cancel) = start_job(job) else { return };
    let packages: Vec<&'static Package> = packages.to_vec();
    // The rows of a module's packages cancel the module's download.
    with(|c| {
        for id in &ids {
            c.jobs.entry(id.to_string()).or_insert_with(|| cancel.clone());
        }
    });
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
            for id in &ids {
                end_job(id);
            }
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
                            r.status = tr!("Prüfsummen stimmen", "Checksums match").into();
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
    let text = uninstall_text(m);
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
    with(|c| c.uninstalling.insert(m.id.to_string()));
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
    fn every_module_has_an_idle_time() {
        let mut config = Config::default();
        for m in MODULES {
            let idle = *module_idle(&mut config, m.id).unwrap_or_else(|| panic!("{} hat keine Zeit", m.id));
            assert_eq!(idle, m.default_idle_s, "{}", m.id);
            assert!(!idle_help(m).is_empty(), "{}", m.id);
        }
        assert_eq!(*module_idle(&mut config, llm::ID).unwrap(), 600, "the language model's too");
        assert_eq!(idle_seconds(" 120 "), Some(120));
        assert_eq!(idle_seconds("2"), None);
        assert_eq!(idle_seconds("zwei"), None);
    }
}
