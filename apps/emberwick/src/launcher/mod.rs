//! Launcher worker (`emberwick.exe --launcher`): a search window on a hotkey for
//! the apps in Start, files by name (Windows Search), notes by meaning (the
//! runtime's semantic search) and photos by what they show (its photo search), with
//! "ask the assistant" and "search the web" last.
//!
//! The sources start on threads before the window exists, so their first answers
//! race the first frame instead of following it.

mod apps;
mod fuzzy;
mod notes;
mod open;
mod photos;
mod results;
mod snapshot;
mod view;
mod winsearch;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_NORMAL;

use emberwick_core::config::{self, Config};
use emberwick_core::files::{self, Kind};
use emberwick_core::{app, info, warn};
use emberwick_ui::gfx::Gfx;
use emberwick_ui::host::{Anchor, Host, RunOptions, WindowSpec};
use emberwick_ui::theme::{AccentPalette, Mode as ThemeMode, Theme};
use emberwick_ui::{text, window};

use crate::worker::Ipc;
use view::{FilesEvent, Launcher, Setup, Sources};

/// Most file hits asked of the index per query.
const FILE_HITS: usize = 24;

#[derive(Debug, Default)]
struct Options {
    folder: Option<PathBuf>,
    snapshot: Option<PathBuf>,
    max_seconds: Option<f64>,
    no_activate: bool,
    /// Typed into the box at start (measurements and tests).
    query: Option<String>,
}

impl Options {
    fn parse(args: impl Iterator<Item = String>) -> Options {
        let mut o = Options::default();
        let mut it = args.peekable();
        while let Some(a) = it.next() {
            match a.as_str() {
                a if a == app::ARG_FOLDER => o.folder = it.next().map(|f| folder_arg(&f)),
                "--snapshot" => o.snapshot = it.next().map(PathBuf::from),
                "--max-seconds" => o.max_seconds = it.next().and_then(|v| v.parse().ok()),
                "--no-activate" => o.no_activate = true,
                "--query" => o.query = it.next(),
                _ => {}
            }
        }
        o
    }
}

/// Repairs what Explorer's classic menu makes of a drive: its command line quotes
/// `%V` as `"C:\"`, and the C runtime reads the backslash before the closing quote as
/// an escaped quote, which leaves `C:"`.
fn folder_arg(arg: &str) -> PathBuf {
    let f = arg.trim().trim_end_matches('"');
    let drive = f.len() == 2 && f.as_bytes()[1] == b':' && f.as_bytes()[0].is_ascii_alphabetic();
    if drive { PathBuf::from(format!("{f}\\")) } else { PathBuf::from(f) }
}

pub fn run(ipc: &Ipc, via: &str) -> i32 {
    let opts = Options::parse(std::env::args().skip(1));
    if let Some(dir) = &opts.snapshot {
        return match snapshot::render_all(dir) {
            Ok(()) => 0,
            Err(e) => {
                warn!("Schnappschüsse fehlgeschlagen: {e}");
                1
            }
        };
    }
    if let Some(s) = opts.max_seconds {
        arm_watchdog(s + 2.0);
    }
    let loaded = Config::load();
    for p in &loaded.problems {
        warn!("Einstellungen: {p}");
    }
    emberwick_core::i18n::init(&loaded.config);
    let config = loaded.config;
    let folder = opts.folder.clone().filter(|f| {
        // Metadata only: a folder from the Explorer menu that is gone is ignored.
        let ok = files::probe(f) == Some(Kind::Dir);
        if !ok {
            warn!("--folder ist kein Ordner, suche überall");
        }
        ok
    });
    info!("Launcher startet (via {via}{})", if folder.is_some() { ", in einem Ordner" } else { "" });

    // The window wakes when a source answers; bound once the window exists.
    let wake = crate::assist::Wake::default();
    let sources = start_sources(&config.launcher, folder.clone(), wake.shared());

    window::init_process();
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(e) => {
            warn!("Grafik startet nicht: {e}");
            return 1;
        }
    };
    let theme = theme_for(&config);
    let mon = window::monitor_at_cursor();
    let s = mon.scale();
    let work = mon.work;
    let work_w = (work.right - work.left) as f32 / s;
    let work_h = (work.bottom - work.top) as f32 / s;
    let width = view::WIDTH.min(work_w - 32.0).round();
    // A fifth down, like Spotlight: the eye is there, and the list has room below.
    let top_dip = (work_h * 0.2).round().min(220.0);
    let max_h = (work_h - top_dip - 24.0).clamp(view::SEARCH_H * 3.0, 640.0);
    let (pw, ph) = ((width * s).round() as i32, (view::SEARCH_H * s).round() as i32);
    let left = work.left + ((work.right - work.left) - pw) / 2;
    let top = work.top + (top_dip * s).round() as i32;
    let mut spec = WindowSpec::popup(
        app::LAUNCHER_OVERLAY_CLASS,
        // Screen readers announce the title.
        app::LAUNCHER.get(),
        RECT {
            left,
            top,
            right: left + pw,
            bottom: top + ph,
        },
    );
    spec.anchor = Anchor::TopLeft;
    spec.no_activate = opts.no_activate;
    let mut host = match Host::new(&gfx, &spec, theme) {
        Ok(h) => h,
        Err(e) => {
            warn!("Fenster startet nicht: {e}");
            return 1;
        }
    };
    wake.bind(host.waker());
    let w = wake.clone();
    ipc.on_command(move || w.wake());
    let font = text::format(&gfx, text::FONT_TEXT, 20.0, DWRITE_FONT_WEIGHT_NORMAL).ok();
    let mut launcher = Launcher::new(Setup {
        ipc: Some(ipc),
        settings: view::settings_of(&config),
        folder,
        sources,
        wake: Some(wake.shared()),
        max_h,
        width,
        query: opts.query.clone(),
        font,
    });
    let report = host.run(
        &mut launcher,
        RunOptions {
            max_seconds: opts.max_seconds,
            no_activate: opts.no_activate,
            continuous: false,
        },
    );
    match report {
        Ok(r) => {
            // An image handed over but long not shown means the display was off,
            // which says nothing about the launcher: both numbers go to the log.
            info!(
                "Erstes Bild nach {:.0} ms (an DWM übergeben nach {:.0} ms), {} Bilder, {:.0} Hz, {} Bildwechsel",
                r.first_frame_ms,
                r.first_present_ms,
                r.frame_count,
                r.refresh_hz,
                r.display_refreshes.map_or("?".to_string(), |n| n.to_string())
            );
            let ms = |v: Option<f64>| v.map_or("–".to_string(), |v| format!("{v:.0} ms"));
            info!(
                "Erste Treffer seit Start: Apps {}, Dateien {}, Notizen nach Bedeutung {}, Fotos {}",
                ms(launcher.first_apps_ms),
                ms(launcher.first_files_ms),
                ms(launcher.first_meaning_ms),
                ms(launcher.first_photos_ms)
            );
            let mb = |b: usize| b as f64 / 1_048_576.0;
            for (name, m) in [("erstes Bild", r.mem_first_frame), ("Spitze", r.mem_peak), ("Ende", r.mem_end)] {
                info!(
                    "Speicher {name}: privat {:.1} MB, Arbeitsseiten {:.1} MB",
                    mb(m.private_bytes),
                    mb(m.working_set)
                );
            }
        }
        Err(e) => warn!("Fenster-Schleife fehlgeschlagen: {e}"),
    }
    0
}

fn start_sources(s: &config::Launcher, folder: Option<PathBuf>, wake: Arc<dyn Fn() + Send + Sync>) -> Sources {
    // Inside a folder only its files and notes count, not the apps.
    let apps = (s.apps && folder.is_none()).then(|| {
        let (tx, rx) = channel();
        let wake = wake.clone();
        spawn("emberwick-apps", move || {
            let t = Instant::now();
            let cached = apps::load_cache();
            if let Some(c) = &cached {
                info!("{} Programme aus dem Cache in {} ms", c.len(), t.elapsed().as_millis());
                let _ = tx.send(c.clone());
                wake();
            }
            match apps::enumerate() {
                Ok(list) => {
                    info!("Startmenü gelesen: {} Programme in {} ms", list.len(), t.elapsed().as_millis());
                    if !cached.as_deref().is_some_and(|c| apps::same(c, &list)) {
                        if let Err(e) = apps::save_cache(&list) {
                            warn!("Programmliste nicht gespeichert: {e}");
                        }
                        let _ = tx.send(list);
                    }
                }
                Err(e) => warn!("Startmenü nicht lesbar: {e}"),
            }
            wake();
        });
        rx
    });
    let files = s.files.then(|| {
        let (qtx, qrx) = channel::<(u64, String)>();
        let (tx, rx) = channel();
        let (wake, scope) = (wake.clone(), folder.clone());
        spawn("emberwick-files", move || files_loop(qrx, scope, tx, wake));
        (qtx, rx)
    });
    let notes = s
        .notes
        .then(|| notes::Notes::start(folder.clone(), true, wake.clone()));
    let photos = s.photos.then(|| photos::Photos::start(folder, wake.clone()));
    Sources {
        apps,
        files,
        notes,
        photos,
    }
}

fn files_loop(
    rx: Receiver<(u64, String)>,
    scope: Option<PathBuf>,
    tx: std::sync::mpsc::Sender<FilesEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let t = Instant::now();
    let index = match winsearch::Index::open() {
        Ok(i) => i,
        Err(e) => {
            warn!("Windows-Suche nicht verfügbar: {e}");
            let _ = tx.send(FilesEvent::Unavailable(e.message()));
            wake();
            return;
        }
    };
    info!("Windows-Suche verbunden nach {} ms", t.elapsed().as_millis());
    while let Some((generation, q)) = latest(&rx) {
        let t = Instant::now();
        match index.search(&q, scope.as_deref(), FILE_HITS) {
            Ok(hits) => {
                info!("Dateien: {} Treffer in {} ms", hits.len(), t.elapsed().as_millis());
                let _ = tx.send(FilesEvent::Hits(generation, hits));
                wake();
            }
            Err(e) => warn!("Dateisuche fehlgeschlagen: {e}"),
        }
    }
}

/// The newest message waiting; blocks for one if none is. `None`: the window is gone.
fn latest<T>(rx: &Receiver<T>) -> Option<T> {
    let mut v = rx.recv().ok()?;
    while let Ok(newer) = rx.try_recv() {
        v = newer;
    }
    Some(v)
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        warn!("Thread {name} startet nicht: {e}");
    }
}

fn theme_for(config: &Config) -> Theme {
    let accent = AccentPalette::system();
    match config.ui.theme {
        config::Theme::System => Theme::system(),
        config::Theme::Light => Theme::new(ThemeMode::Light, accent),
        config::Theme::Dark => Theme::new(ThemeMode::Dark, accent),
    }
}

/// Automated runs must end even if the window loop hangs.
fn arm_watchdog(seconds: f64) {
    spawn("emberwick-watchdog", move || {
        std::thread::sleep(Duration::from_secs_f64(seconds.max(0.5)));
        warn!("Watchdog: Launcher hängt, wird beendet");
        std::process::exit(3);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_parse() {
        let o = Options::parse(
            ["--launcher", "--folder", r"C:\Notizen", "--query", "brot", "--max-seconds", "2", "--via", "hotkey"]
                .into_iter()
                .map(String::from),
        );
        assert_eq!(o.folder.as_deref(), Some(std::path::Path::new(r"C:\Notizen")));
        assert_eq!(o.query.as_deref(), Some("brot"));
        assert_eq!(o.max_seconds, Some(2.0));
        assert!(!o.no_activate && o.snapshot.is_none());
        let folder = |arg: &str| Options::parse(["--launcher", "--folder", arg].into_iter().map(String::from)).folder;
        // Explorer's classic menu on a drive (`"%V"` with `C:\`).
        assert_eq!(folder("C:\"").as_deref(), Some(std::path::Path::new(r"C:\")));
        assert_eq!(folder(r"D:\Fotos\Urlaub 2026").as_deref(), Some(std::path::Path::new(r"D:\Fotos\Urlaub 2026")));
        assert_eq!(folder(r"\\nas\Fotos").as_deref(), Some(std::path::Path::new(r"\\nas\Fotos")));
    }

    #[test]
    fn only_the_newest_query_counts() {
        let (tx, rx) = channel();
        for i in 0..5 {
            tx.send(i).unwrap();
        }
        assert_eq!(latest(&rx), Some(4));
        drop(tx);
        assert_eq!(latest(&rx), None);
    }
}
