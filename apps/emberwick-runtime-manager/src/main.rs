//! `emberwick-runtime-manager.exe`: the window of the runtime, "Emberwick Runtime" in the
//! Start menu. Without arguments it shows the overview of the local runtime; `--page` opens
//! a module, the models, the programs or the info (`pages::parse`), also in a window that
//! is already open. `--install <name>` opens the page Models at a module, a package or the
//! local language model and asks before it downloads (`install::Target`); apps link here
//! instead of downloading themselves. `--record` opens the wake word page with the form
//! for a new phrase (the app links there). The runtime starts it with `--consent <id>`
//! when a program asks for a folder; then it only shows the consent dialog. It runs while
//! a window is open.
//!
//! Development options (`--demo` with sample data instead of the runtime, `--demo-llm`,
//! `--demo-mic allowed|ask|blocked` for Windows' microphone switches in the demo,
//! `--group`, `--offscreen`, `--snapshot`, `--do` with synthetic input
//! (`emberwick_fluent::script`), `--bench`, `--theme`, `--page`, `--for`) never apply to a
//! real consent request: the dialog takes them only together with `--demo`.

#![windows_subsystem = "windows"]

mod consent;
mod demo;
mod format;
mod install;
mod pages;
mod rpc;
mod uninstall;
mod window;

use std::path::PathBuf;
use std::time::Instant;

use emberwick_core::config::Theme;
use emberwick_core::{app, files};
use emberwick_fluent::win;
use slint::ComponentHandle;

slint::include_modules!();

/// Name for `runtime.hello`. The runtime trusts the program file; the name only tells
/// the manager's own window apart from other programs started from its file.
pub const CLIENT_NAME: &str = emberwick_core::app::RUNTIME_MANAGER_CLIENT_NAME;

#[derive(Default)]
pub struct Options {
    pub consent: Option<String>,
    pub demo: bool,
    pub offscreen: bool,
    /// Quit after this many seconds; a watchdog ends the process if the UI hangs.
    pub run_for: Option<f64>,
    pub snapshot: Option<PathBuf>,
    /// Appends first frame and memory to this file, then quits.
    pub bench: Option<PathBuf>,
    pub theme: Option<Theme>,
    pub page: Option<i32>,
    /// `--install`: shown on the page Models with its confirmation.
    pub install: Option<install::Target>,
    /// With `--demo`: the state of the local language model, instead of asking Foundry.
    pub demo_llm: Option<window::LlmDemo>,
    /// With `--demo`: the group of the page Models to scroll to, for snapshots.
    pub group: Option<String>,
    /// `--record`: the wake word page with the form for a new phrase open.
    pub record: bool,
    /// `--demo-mic`: what the demo says Windows allows (`allowed`, `ask`, `blocked`).
    pub demo_mic: Option<String>,
    /// `--do`: clicks, typing and snapshots, then quit.
    pub script: Vec<emberwick_fluent::script::Step>,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = String>) -> Options {
        let mut o = Options::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                a if a == app::ARG_CONSENT => o.consent = Some(args.next().unwrap_or_default()),
                "--demo" => o.demo = true,
                "--offscreen" => o.offscreen = true,
                "--for" => o.run_for = args.next().and_then(|v| v.parse().ok()),
                "--snapshot" => o.snapshot = args.next().map(PathBuf::from),
                "--bench" => o.bench = args.next().map(PathBuf::from),
                "--theme" => {
                    o.theme = args.next().map(|v| match v.as_str() {
                        "hell" | "light" => Theme::Light,
                        "dunkel" | "dark" => Theme::Dark,
                        _ => Theme::System,
                    })
                }
                "--page" => o.page = args.next().and_then(|v| pages::parse(&v)),
                "--install" => {
                    o.install = args.next().and_then(|v| install::Target::parse(&v));
                    // A name this version doesn't know still opens the models.
                    o.page.get_or_insert(pages::MODELS);
                }
                "--demo-llm" => o.demo_llm = args.next().and_then(|v| window::LlmDemo::parse(&v)),
                "--group" => o.group = args.next(),
                "--record" => o.record = true,
                "--demo-mic" => o.demo_mic = args.next(),
                "--do" => match args.next().map(|s| emberwick_fluent::script::parse(&s)) {
                    Some(Ok(steps)) => o.script.extend(steps),
                    Some(Err(e)) => emberwick_core::warn!("--do: {e}"),
                    None => {}
                },
                // Read by `emberwick_core::i18n::init`.
                emberwick_core::i18n::ARG_LANG => {
                    args.next();
                }
                _ => {}
            }
        }
        if o.consent.is_some() && !o.demo {
            // A real request: the dialog shows on screen, in front, for its full time.
            let consent = o.consent.take();
            o = Options {
                consent,
                ..Options::default()
            };
        }
        // The form is on the wake word page, whatever `--page` says.
        if o.record {
            o.page = pages::module("wakeword");
        }
        if o.snapshot.is_some() || o.bench.is_some() || !o.script.is_empty() {
            o.offscreen = true;
            o.run_for.get_or_insert(20.0);
        }
        o
    }
}

fn main() {
    let started = Instant::now();
    // The installed manager takes no development overrides from whoever started it (see
    // `emberwick_runtime_client::overrides`). Before any thread exists.
    let ignored = if emberwick_runtime_client::overrides::installed_as(app::RUNTIME_REG_MANAGER) {
        // SAFETY: first thing in main, no other thread runs yet.
        unsafe { emberwick_runtime_client::overrides::remove_overrides() }
    } else {
        Vec::new()
    };
    let options = Options::parse(std::env::args().skip(1));
    files::init(if options.consent.is_some() {
        files::Role::ManagerConsent
    } else {
        files::Role::Manager
    });
    if !ignored.is_empty() {
        emberwick_core::warn!(
            "Installierte Verwaltung: Entwickler-Variablen ignoriert: {}",
            ignored.join(", ")
        );
    }
    emberwick_fluent::bench::select_backend("software", options.offscreen);
    let code = match options.consent.clone() {
        Some(id) => consent::run(&id, &options, started),
        None => window::run(&options, started),
    };
    std::process::exit(code);
}

/// Theme and language of a new window; the config is read once per process.
pub fn theme_of(options: &Options, config: &emberwick_core::config::Config) -> Theme {
    options.theme.unwrap_or(config.ui.theme)
}

pub fn theme_index(theme: Theme) -> i32 {
    match theme {
        Theme::System => 0,
        Theme::Light => 1,
        Theme::Dark => 2,
    }
}

/// German is the source language of the .slint files, so it has no bundle.
pub fn apply_language() {
    use emberwick_core::i18n::{self, Lang};
    let code = match i18n::lang() {
        Lang::De => "",
        Lang::En => "en",
    };
    if let Err(e) = slint::select_bundled_translation(code) {
        emberwick_core::warn!("Slint-Übersetzung „{code}“ nicht verfügbar: {e}");
    }
}

/// Runs `then` once winit created the native window: icon, title bar, markers.
pub fn when_native<C: ComponentHandle + 'static>(
    ui: &C,
    then: impl FnOnce(&C, windows::Win32::Foundation::HWND) + 'static,
) {
    let weak = ui.as_weak();
    let setup = slint::spawn_local(async move {
        use slint::winit_030::WinitWindowAccessor;
        let Some(ui) = weak.upgrade() else { return };
        // Dropped at once: a kept reference would keep the window alive after hide().
        let _ = ui.window().winit_window().await;
        if let Some(hwnd) = win::hwnd(ui.window()) {
            win::set_icon(hwnd);
            then(&ui, hwnd);
        }
    });
    if let Err(e) = setup {
        emberwick_core::warn!("Fenster-Einrichtung nicht möglich: {e}");
    }
}

/// `--snapshot` and `--bench` once the first frame is up, then quit.
pub fn finish_dev_run<C: ComponentHandle + 'static>(
    ui: &C,
    options: &Options,
    started: Instant,
    what: &'static str,
) -> Option<slint::Timer> {
    if !options.script.is_empty() {
        // The snapshot comes after the steps.
        let mut steps = options.script.clone();
        if let Some(path) = &options.snapshot {
            steps.push(emberwick_fluent::script::Step::Wait(1500));
            steps.push(emberwick_fluent::script::Step::Snap(path.clone()));
        }
        emberwick_fluent::script::run(ui, steps, emberwick_fluent::script::save_png);
        return None;
    }
    if options.snapshot.is_none() && options.bench.is_none() {
        return None;
    }
    let first = emberwick_fluent::bench::FirstFrame::watch(ui, started);
    let (snapshot, bench) = (options.snapshot.clone(), options.bench.clone());
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_millis(1500),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(path) = &bench {
                emberwick_fluent::bench::write_line(path, what, first.get());
            }
            if let Some(path) = &snapshot
                && let Err(e) = emberwick_fluent::script::save_png(ui.window(), path)
            {
                emberwick_core::error!("Schnappschuss fehlgeschlagen: {e}");
            }
            let _ = slint::quit_event_loop();
        },
    );
    Some(timer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Options {
        Options::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn a_real_consent_request_takes_no_development_options() {
        let o = parse(&[
            "--consent",
            "abc",
            "--offscreen",
            "--snapshot",
            "x.png",
            "--for",
            "1",
            "--do",
            "click:10,10",
            "--demo-mic",
            "blocked",
        ]);
        assert_eq!(o.consent.as_deref(), Some("abc"));
        assert!(!o.offscreen && o.snapshot.is_none() && o.run_for.is_none());
        assert!(o.script.is_empty() && o.demo_mic.is_none());
        let o = parse(&[
            "--consent",
            "abc",
            "--demo",
            "--snapshot",
            "x.png",
            "--theme",
            "dark",
        ]);
        assert!(o.demo && o.offscreen && o.snapshot.is_some());
        assert_eq!(o.theme, Some(Theme::Dark));
        let o = parse(&["--page", "freigaben", "--bench", "b.txt"]);
        assert_eq!(o.page, Some(pages::PROGRAMS));
        assert!(o.offscreen && o.run_for.is_some());
        let o = parse(&["--consent", "abc", "--install", "vad"]);
        assert!(o.install.is_none(), "a consent request installs nothing");
    }

    #[test]
    fn install_opens_the_models_at_its_target() {
        let o = parse(&["--install", "weckwort"]);
        assert_eq!(o.install, Some(install::Target::Module("wakeword")));
        assert_eq!(o.page, Some(pages::MODELS));
        let o = parse(&["--install", "vad", "--page", "info"]);
        assert_eq!(o.install, Some(install::Target::Package("vad")));
        assert_eq!(o.page, Some(pages::INFO));
        let o = parse(&["--install", "nichts"]);
        assert_eq!((o.install, o.page), (None, Some(pages::MODELS)));
        assert!(parse(&["--demo", "--demo-llm", "missing"]).demo_llm.is_some());
    }

    #[test]
    fn record_opens_the_wake_word_page() {
        let o = parse(&["--record"]);
        assert!(o.record && !o.offscreen);
        assert_eq!(o.page, pages::module("wakeword"));
        let o = parse(&["--page", "programme", "--record"]);
        assert_eq!(o.page, pages::module("wakeword"));
        let o = parse(&["--demo", "--do", "wait:10", "--demo-mic", "ask"]);
        assert!(o.offscreen && o.script.len() == 1);
        assert_eq!(o.demo_mic.as_deref(), Some("ask"));
    }

    #[test]
    fn every_slint_text_has_an_english_translation() {
        let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        emberwick_fluent::translations::assert_complete(
            &[&ui, emberwick_fluent::translations::ui_dir()],
            include_str!("../translations/en/LC_MESSAGES/emberwick-runtime-manager.po"),
        );
    }
}
