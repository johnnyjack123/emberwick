//! Client app: chat history and one tab per feature with its settings and the runtime
//! modules it needs, plus the general settings. Models are downloaded in {Runtime}:
//! `--page modelle` opens them there.
//!
//! Started by the background process (or from the Start menu) and closed by the
//! user; it is not resident, so it may use more memory than the daemon.

#![windows_subsystem = "windows"]

mod apikey;
mod catalog;
mod daemon;
mod foundry_setup;
mod history;
mod info;
mod instance;
mod markdown;
mod needs;
mod script;
mod search_page;
mod settings;
mod ui;
mod wakeword_page;
mod win;

slint::include_modules!();

/// Tabs of `ui/app.slint`, in the order of the navigation pane.
pub mod page {
    pub const HISTORY: i32 = 0;
    pub const ASSISTANT: i32 = 1;
    pub const SCREEN: i32 = 2;
    pub const SPEECH: i32 = 3;
    pub const TTS: i32 = 4;
    pub const WAKEWORD: i32 = 5;
    pub const SEARCH: i32 = 6;
    pub const PHOTOS: i32 = 7;
    /// No tab any more: the models are in {Runtime}, which `--page modelle` opens.
    pub const MODELS: i32 = 8;
    pub const GENERAL: i32 = 9;

    /// A tab by the name `--page` takes (German or English) or its number. The names
    /// of the tabs before there was one per feature still work.
    pub fn parse(name: &str) -> Option<i32> {
        Some(match name {
            "verlauf" | "history" => HISTORY,
            "assistent" | "assistant" => ASSISTANT,
            "bildschirmsuche" | "screen" => SCREEN,
            "spracherkennung" | "speech" => SPEECH,
            "sprachausgabe" | "tts" => TTS,
            "weckwort" | "wakeword" => WAKEWORD,
            "suche" | "search" => SEARCH,
            "fotos" | "photos" => PHOTOS,
            "modelle" | "models" => MODELS,
            "allgemein" | "general" | "einstellungen" | "settings" | "info" => GENERAL,
            n => return n.parse().ok().filter(|p| (HISTORY..=GENERAL).contains(p)),
        })
    }
}

use emberwick_models::{self as models, http};

use std::path::PathBuf;
use std::time::{Duration, Instant};

use emberwick_core::config::{Config, Theme};
use emberwick_core::tr;
use slint::{CloseRequestResponse, ComponentHandle, Timer};

#[cfg(feature = "renderer-software")]
const DEFAULT_RENDERER: &str = "software";
#[cfg(all(not(feature = "renderer-software"), feature = "renderer-femtovg"))]
const DEFAULT_RENDERER: &str = "femtovg";
#[cfg(all(
    not(feature = "renderer-software"),
    not(feature = "renderer-femtovg"),
    feature = "renderer-femtovg-wgpu"
))]
const DEFAULT_RENDERER: &str = "femtovg-wgpu";

/// Far outside any desktop; -32000 would be the position Windows uses for minimised
/// windows.
const OFFSCREEN: i32 = -20000;

/// Development options. Users start the app without arguments.
#[derive(Default)]
struct Options {
    /// Quit after this many seconds; a watchdog ends the process if the UI hangs.
    run_for: Option<f64>,
    page: Option<i32>,
    theme: Option<Theme>,
    /// Opens this conversation on the history page.
    select: Option<i32>,
    /// Synthetic input and snapshots, see `script.rs`; quits when done.
    script: Vec<script::Step>,
    /// Appends startup, memory and scrolling figures to this file, then quits.
    bench: Option<PathBuf>,
    renderer: Option<String>,
    /// Places the window outside the visible desktop (for snapshots and benchmarks).
    offscreen: bool,
    /// The Suche page shows synthetic folders and never asks the runtime.
    search_demo: bool,
    /// The wake word cards show synthetic phrases, never ask the runtime and save nothing.
    wake_demo: bool,
}

impl Options {
    /// Snapshots, benchmarks and timed runs: they leave the background process alone.
    fn development(&self) -> bool {
        self.run_for.is_some()
            || self.offscreen
            || self.bench.is_some()
            || !self.script.is_empty()
            || self.search_demo
            || self.wake_demo
    }
}

fn parse_options() -> Options {
    let mut o = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--for" => o.run_for = args.next().and_then(|v| v.parse().ok()),
            "--page" => o.page = args.next().and_then(|v| page::parse(&v)),
            "--theme" => {
                o.theme = args.next().map(|v| match v.as_str() {
                    "hell" | "light" => Theme::Light,
                    "dunkel" | "dark" => Theme::Dark,
                    _ => Theme::System,
                })
            }
            "--select" => o.select = args.next().and_then(|v| v.parse().ok()),
            "--snapshot" => {
                if let Some(path) = args.next() {
                    o.script.push(script::Step::Wait(1200));
                    o.script.push(script::Step::Snap(PathBuf::from(path)));
                }
            }
            "--do" => match args.next().map(|s| script::parse(&s)) {
                Some(Ok(steps)) => o.script.extend(steps),
                Some(Err(e)) => emberwick_core::warn!("--do: {e}"),
                None => {}
            },
            "--bench" => o.bench = args.next().map(PathBuf::from),
            "--renderer" => o.renderer = args.next(),
            "--offscreen" => o.offscreen = true,
            "--search-demo" => o.search_demo = true,
            "--wake-demo" => o.wake_demo = true,
            // Read by `emberwick_core::i18n::init`.
            emberwick_core::i18n::ARG_LANG => {
                args.next();
            }
            _ => {}
        }
    }
    if !o.script.is_empty() || o.bench.is_some() {
        o.offscreen = true;
        o.run_for.get_or_insert(30.0);
    }
    o
}

fn main() {
    let started = Instant::now();
    let options = parse_options();
    emberwick_core::files::init(emberwick_core::files::Role::App);

    if options.page == Some(page::MODELS) && !options.development() {
        // The models moved to {Runtime}; old links still land there.
        if let Err(e) = info::spawn_runtime_manager("--page modelle") {
            emberwick_core::warn!("Laufzeit-Verwaltung nicht gestartet: {e}");
        }
        return;
    }
    let Some(_instance) = instance::acquire() else {
        let to_front = !options.offscreen;
        if instance::activate_existing(to_front, options.page) {
            emberwick_core::info!(
                "Zweite Instanz: laufendes Fenster gefunden{}",
                if to_front {
                    " und nach vorn geholt"
                } else {
                    " (Entwicklungslauf, ohne Fokuswechsel)"
                }
            );
        } else {
            emberwick_core::warn!("Zweite Instanz, aber kein Fenster der ersten gefunden");
        }
        return;
    };
    // Tests and development runs with their own data folder never start the user's.
    if !options.development() && !emberwick_core::paths::data_dir_redirected() {
        daemon::ensure_running();
    }

    let renderer = options
        .renderer
        .clone()
        .unwrap_or_else(|| DEFAULT_RENDERER.to_string());
    let mut selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(renderer.clone());
    if options.offscreen {
        // Development runs must not take the focus or a taskbar slot from the user.
        selector = selector.with_winit_window_attributes_hook(|attrs| {
            use slint::winit_030::winit;
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs
                .with_active(false)
                .with_skip_taskbar(true)
                .with_position(winit::dpi::PhysicalPosition::new(OFFSCREEN, OFFSCREEN))
        });
    }
    if let Err(e) = selector.select() {
        emberwick_core::warn!("Renderer {renderer} nicht verfügbar, Standard wird verwendet: {e}");
    }

    let loaded = Config::load();
    let config = loaded.config.clone();
    emberwick_core::i18n::init(&config);
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            emberwick_core::error!("Fenster konnte nicht erstellt werden: {e}");
            return;
        }
    };
    apply_theme(&ui, options.theme.unwrap_or(config.ui.theme));
    ui::apply_language(&ui);

    settings::init(&ui, &loaded);
    history::init(
        &ui,
        config.history.enabled,
        config.assistant.extended_metadata,
    );
    needs::init(&ui, !options.development());
    search_page::init(&ui, options.search_demo);
    info::init(&ui, &renderer);
    wakeword_page::init(&ui, &config, options.wake_demo);
    wire_app_state(&ui);

    if let Some(page) = options.page.filter(|p| *p != page::MODELS) {
        ui.global::<AppState>().set_page(page);
        page_changed(&ui, page);
    }
    if let Some(id) = options.select {
        ui.global::<HistoryState>().invoke_select(id);
    }

    if options.offscreen {
        ui.window()
            .set_position(slint::PhysicalPosition::new(OFFSCREEN, OFFSCREEN));
    }
    let frames = options.bench.as_ref().map(|_| watch_frames(&ui, started));
    if frames.is_none() {
        follow_page_requests(&ui);
    }
    if let Err(e) = ui.show() {
        emberwick_core::error!("Fenster konnte nicht angezeigt werden: {e}");
        return;
    }
    // winit creates the window only once the event loop runs, so right after show()
    // there is no handle yet for the icon, the title bar and the instance marker.
    let weak = ui.as_weak();
    let setup = slint::spawn_local(async move {
        use slint::winit_030::WinitWindowAccessor;
        let Some(ui) = weak.upgrade() else { return };
        // Dropped at once: a kept reference would keep the window alive after hide().
        let _ = ui.window().winit_window().await;
        if let Some(hwnd) = win::hwnd(ui.window()) {
            win::set_icon(hwnd);
            instance::mark(hwnd);
            style_title_bar(&ui);
        }
    });
    if let Err(e) = setup {
        emberwick_core::warn!("Fenster-Einrichtung nicht möglich: {e}");
    }
    history::purge_in_background(&ui, config.history.retention_days);

    let _quit_timer = options.run_for.map(quit_after);
    if !options.script.is_empty() {
        script::run(&ui, options.script.clone());
    }
    let _bench_timer = options
        .bench
        .clone()
        .zip(frames)
        .map(|(path, watch)| bench_later(&ui, path, watch, &renderer));

    if let Err(e) = slint::run_event_loop() {
        emberwick_core::error!("Ereignisschleife beendet mit Fehler: {e}");
    }
    let _ = ui.hide();
}

fn wire_app_state(ui: &AppWindow) {
    let state = ui.global::<AppState>();
    let w = ui.as_weak();
    state.on_page_changed(move |page| page_changed(&w.unwrap(), page));
    let w = ui.as_weak();
    state.on_dismiss_toast(move || ui::dismiss_toast(&w.unwrap()));
    let w = ui.as_weak();
    state.on_toast_action_clicked(move |id| {
        let ui = w.unwrap();
        ui::dismiss_toast(&ui);
        if id == daemon::START {
            info::start_background(&ui);
        }
    });
    let w = ui.as_weak();
    state.on_dialog_cancelled(move || ui::close_dialog(&w.unwrap()));
    let w = ui.as_weak();
    state.on_dialog_confirmed(move |action| {
        let ui = w.unwrap();
        ui::close_dialog(&ui);
        match action.as_str() {
            "delete-conversation" => history::delete_confirmed(&ui),
            "clear-history" => history::clear_confirmed(&ui),
            "reset-settings" => settings::reset_to_defaults(&ui),
            foundry_setup::ACTION => foundry_setup::confirmed(&ui),
            a if a.starts_with("remove-key:") => {
                apikey::remove_confirmed(&ui, &a["remove-key:".len()..])
            }
            a if a.starts_with(search_page::REMOVE_ACTION) => {
                search_page::remove_confirmed(&ui, &a[search_page::REMOVE_ACTION.len()..])
            }
            "close" => {
                let _ = slint::quit_event_loop();
            }
            other => emberwick_core::warn!("Unbekannte Dialogaktion: {other}"),
        }
    });

    let w = ui.as_weak();
    ui.window().on_close_requested(move || {
        let ui = w.unwrap();
        let dirty = settings::is_dirty();
        let busy = foundry_setup::busy();
        if !dirty && !busy {
            let _ = slint::quit_event_loop();
            return CloseRequestResponse::HideWindow;
        }
        let text = match (dirty, busy) {
            (true, true) => tr!(
                "Es gibt ungespeicherte Einstellungen, und ein Download läuft noch. Beim Beenden gehen die Änderungen verloren und der Download wird abgebrochen.",
                "You have unsaved settings, and a download is still running. If you quit, the changes are lost and the download is cancelled."
            ),
            (true, false) => tr!(
                "Es gibt ungespeicherte Einstellungen. Beim Beenden gehen sie verloren.",
                "You have unsaved settings. If you quit, they're lost."
            ),
            _ => tr!(
                "Ein Download läuft noch. Beim Beenden wird er abgebrochen und muss später neu beginnen.",
                "A download is still running. If you quit, it's cancelled and has to start over later."
            ),
        };
        ui::confirm(&ui, tr!("Trotzdem beenden?", "Quit anyway?"), text, tr!("Beenden", "Quit"), "close");
        CloseRequestResponse::KeepWindowShown
    });
}

pub(crate) fn page_changed(ui: &AppWindow, shown: i32) {
    if !matches!(shown, page::SEARCH | page::PHOTOS) {
        search_page::page_hidden();
    }
    // Tabs with module lines show whether the models are there and what the runtime says.
    if matches!(
        shown,
        page::SCREEN | page::SPEECH | page::TTS | page::WAKEWORD | page::SEARCH | page::PHOTOS
    ) {
        needs::refresh(ui);
    }
    match shown {
        page::ASSISTANT => {
            settings::page_shown(ui);
            wakeword_page::page_shown(ui);
        }
        page::SPEECH => wakeword_page::microphone_shown(ui),
        page::GENERAL => info::refresh(ui),
        page::TTS => settings::reread_voices(ui),
        page::SEARCH | page::PHOTOS => search_page::page_shown(ui),
        page::WAKEWORD => wakeword_page::page_shown(ui),
        _ => {}
    }
}

thread_local! {
    static THEME: std::cell::Cell<Theme> = const { std::cell::Cell::new(Theme::System) };
}

/// Switches the colour scheme of the widgets and the title bar.
pub fn apply_theme(ui: &AppWindow, theme: Theme) {
    THEME.with(|t| t.set(theme));
    ui.invoke_set_theme(match theme {
        Theme::System => 0,
        Theme::Light => 1,
        Theme::Dark => 2,
    });
    style_title_bar(ui);
}

fn style_title_bar(ui: &AppWindow) {
    let dark = match THEME.with(std::cell::Cell::get) {
        Theme::Light => false,
        Theme::Dark => true,
        Theme::System => emberwick_ui::theme::system_mode() == emberwick_ui::theme::Mode::Dark,
    };
    if let Some(hwnd) = win::hwnd(ui.window()) {
        win::style_title_bar(hwnd, dark);
    }
}

/// A second start with `--page` (the launcher opening the Suche page) leaves the page
/// on our window; it is taken when the window gets the focus. Without one, the wake word
/// pages read again: the user may come back from recording in the runtime's window.
fn follow_page_requests(ui: &AppWindow) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_, event| {
        if matches!(event, winit::event::WindowEvent::Focused(true))
            && let Some(ui) = weak.upgrade()
        {
            match win::hwnd(ui.window()).and_then(instance::take_requested_page) {
                Some(page) if (page::HISTORY..=page::GENERAL).contains(&page) && page != page::MODELS => {
                    ui.global::<AppState>().set_page(page);
                    page_changed(&ui, page);
                }
                _ => wakeword_page::refocused(&ui, ui.global::<AppState>().get_page()),
            }
        }
        EventResult::Propagate
    });
}

/// Ends the event loop after `secs`; if that does not happen, ends the process.
fn quit_after(secs: f64) -> Timer {
    let secs = secs.clamp(0.5, 600.0);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(secs + 5.0));
        emberwick_core::warn!("Watchdog: Fenster hat sich nicht rechtzeitig beendet");
        std::process::exit(3);
    });
    let timer = Timer::default();
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_secs_f64(secs),
        || {
            let _ = slint::quit_event_loop();
        },
    );
    timer
}

/// Frame timings for `--bench`.
#[derive(Default)]
struct FrameWatch {
    /// From process start until the window showed its first frame.
    first: std::cell::Cell<Option<Duration>>,
    /// How long each later frame took to draw and present.
    frames: std::cell::RefCell<Vec<Duration>>,
    probe: std::cell::RefCell<Option<Timer>>,
}

fn watch_frames(ui: &AppWindow, started: Instant) -> std::rc::Rc<FrameWatch> {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
    let watch = std::rc::Rc::new(FrameWatch::default());

    // Slint draws the first frame before it makes the window visible, and not in
    // response to a redraw event, so visibility marks the first frame.
    let probe = Timer::default();
    let (w, weak) = (std::rc::Rc::downgrade(&watch), ui.as_weak());
    probe.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(1),
        move || {
            let (Some(w), Some(ui)) = (w.upgrade(), weak.upgrade()) else {
                return;
            };
            if w.first.get().is_none() && win::hwnd(ui.window()).is_some_and(win::is_visible) {
                w.first.set(Some(started.elapsed()));
                if let Some(t) = w.probe.borrow().as_ref() {
                    t.stop();
                }
            }
        },
    );
    *watch.probe.borrow_mut() = Some(probe);

    let w = watch.clone();
    ui.window().on_winit_window_event(move |_, event| {
        if matches!(event, winit::event::WindowEvent::RedrawRequested) {
            let begin = Instant::now();
            let w = w.clone();
            // Slint draws and presents while handling this event; the next turn of
            // the event loop comes after that.
            slint::Timer::single_shot(Duration::ZERO, move || {
                w.frames.borrow_mut().push(begin.elapsed());
            });
        }
        EventResult::Propagate
    });
    watch
}

const BENCH_SCROLL_STEPS: u32 = 120;
const BENCH_SCROLL_EVERY: Duration = Duration::from_millis(16);

/// Measures memory after startup, then scrolls the open conversation (or the list)
/// at about 60 steps per second and records how long the frames took, then quits.
fn bench_later(
    ui: &AppWindow,
    path: PathBuf,
    watch: std::rc::Rc<FrameWatch>,
    renderer: &str,
) -> Timer {
    let weak = ui.as_weak();
    let renderer = renderer.to_string();
    let timer = Timer::default();
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(1500),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let idle = win::memory();
            watch.frames.borrow_mut().clear();
            let at = if ui.global::<HistoryState>().get_selected_id() >= 0 {
                slint::LogicalPosition::new(800.0, 400.0)
            } else {
                slint::LogicalPosition::new(411.0, 400.0)
            };
            let step = std::rc::Rc::new(std::cell::Cell::new(0u32));
            let scroller = Timer::default();
            let weak = ui.as_weak();
            let renderer = renderer.clone();
            let path = path.clone();
            let watch = watch.clone();
            scroller.start(slint::TimerMode::Repeated, BENCH_SCROLL_EVERY, move || {
                let Some(ui) = weak.upgrade() else { return };
                let i = step.get();
                step.set(i + 1);
                if i < BENCH_SCROLL_STEPS {
                    // 200 px down, 200 px up, and again: stays inside even a short
                    // conversation, so every step moves the content.
                    let delta_y = if (i / 10).is_multiple_of(2) {
                        -20.0
                    } else {
                        20.0
                    };
                    ui.window()
                        .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                            position: at,
                            delta_x: 0.0,
                            delta_y,
                        });
                } else if i == BENCH_SCROLL_STEPS + 20 {
                    write_bench(&ui, &path, &renderer, &watch, idle);
                    let _ = slint::quit_event_loop();
                }
            });
            // Must outlive this callback; the bench ends the process soon after.
            std::mem::forget(scroller);
        },
    );
    timer
}

fn write_bench(
    ui: &AppWindow,
    path: &std::path::Path,
    renderer: &str,
    watch: &FrameWatch,
    idle: (u64, u64),
) {
    let mb = |b: u64| b as f64 / 1048576.0;
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let mut frames = watch.frames.borrow().clone();
    frames.sort();
    let pick = |q: f64| {
        frames
            .get(((frames.len() as f64 - 1.0) * q).round() as usize)
            .map_or(-1.0, |d| ms(*d))
    };
    let (private, ws) = win::memory();
    let line = format!(
        "renderer={renderer} page={} first_frame_ms={:.0} idle_private_mb={:.1} idle_ws_mb={:.1} \
         scroll_frames={} frame_ms_median={:.1} frame_ms_p95={:.1} frame_ms_max={:.1} \
         after_private_mb={:.1} after_ws_mb={:.1}\n",
        ui.global::<AppState>().get_page(),
        watch.first.get().map_or(-1.0, ms),
        mb(idle.0),
        mb(idle.1),
        frames.len(),
        pick(0.5),
        pick(0.95),
        pick(1.0),
        mb(private),
        mb(ws),
    );
    let _ = emberwick_core::files::append_user_file(path, line);
}
