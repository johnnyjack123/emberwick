//! Assistant worker (`emberwick.exe --assist`): the pill above the taskbar with
//! dictation, optional screen context and streamed answers.
//!
//! Start order matters for latency: the microphone opens before anything
//! else (the user may already be talking), the speech engine and the model
//! list load in the background, and only then is the window created.

mod chat;
use emberwick_assist::history;
mod image;
mod jobs;
mod mock;
mod options;
mod pill;
mod read_aloud;
pub(crate) mod snapshot;
mod voice;
mod wake;

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::RECT;

use emberwick_core::config::{self, Config};
use emberwick_core::{info, warn};
use emberwick_speech::Mode;
use emberwick_ui::gfx::Gfx;
use emberwick_ui::host::{Anchor, Host, RunOptions, Waker, WindowSpec};
use emberwick_ui::metrics::{ms_since_process_start, summary};
use emberwick_ui::theme::{AccentPalette, Mode as ThemeMode, Theme};
use emberwick_ui::window;

use crate::worker::Ipc;
use options::Options;
use pill::{Pill, Setup};

/// Wakes the frame loop from worker threads. Bound late: the dictation
/// starts before the window (and its waker) exists, and events from that
/// time simply wait in their channels for the first frame.
#[derive(Clone, Default)]
pub struct Wake(Arc<OnceLock<Waker>>);

impl Wake {
    pub(crate) fn bind(&self, w: Waker) {
        let _ = self.0.set(w);
    }

    pub fn wake(&self) {
        if let Some(w) = self.0.get() {
            w.wake();
        }
    }

    pub fn boxed(&self) -> Box<dyn Fn() + Send + Sync> {
        let w = self.clone();
        Box::new(move || w.wake())
    }

    pub fn shared(&self) -> Arc<dyn Fn() + Send + Sync> {
        let w = self.clone();
        Arc::new(move || w.wake())
    }
}

/// Milliseconds since the process started, for the latency log.
pub fn now_ms() -> f64 {
    ms_since_process_start()
}

pub fn run(ipc: &Ipc, via: &str) -> i32 {
    let (opts, problems) = Options::from_args();
    for p in &problems {
        warn!("Option: {p}");
    }
    // Development flags name files outside the worker's folders: readable while it runs.
    let named = opts.wav.iter().chain(opts.screen_image.as_ref());
    let _granted = match named.map(emberwick_core::files::grant_read).collect::<Result<Vec<_>, _>>() {
        Ok(g) => g,
        Err(e) => {
            warn!("Datei nicht lesbar: {e}");
            return 1;
        }
    };
    if let Some(dir) = &opts.snapshot_dir {
        return match snapshot::render_all(dir, &opts) {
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
    let wake = Wake::default();
    // Before the microphone: a wake pill's dictation waits for the audio around the
    // wake word, and the wake word pauses while the pill listens.
    if opts.wav.is_empty() {
        self::wake::start(&config, via);
    }

    // The microphone first: everything else can happen while it listens.
    let mode = if via == "hold" {
        Mode::PushToTalk
    } else {
        Mode::Continuous
    };
    let mut wavs: VecDeque<_> = opts.wav.iter().cloned().collect();
    // A question typed in the launcher needs no microphone.
    let dictate = !opts.no_mic && via != crate::Via::Launcher.as_str();
    let voice = (dictate || !opts.wav.is_empty())
        .then(|| pill::start_voice(&config, mode, &mut wavs, &opts, &wake));

    let history = Some(history::Writer::start(&config.history));
    let backend = if opts.mock_llm {
        chat::mock_backend(&opts, &config.assistant)
    } else {
        chat::Backend::for_question(&config)
    };
    let images = chat::image_support(&backend.provider, &opts, wake.clone());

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
    let width = pill::WIDTH.min(work_w - 24.0).round();
    let max_h = pill::MAX_H.min(work_h * 0.75).max(pill::INPUT_H * 3.0);
    let (pw, ph) = (
        (width * s).round() as i32,
        (pill::INPUT_H * s).round() as i32,
    );
    let left = work.left + ((work.right - work.left) - pw) / 2;
    let bottom = work.bottom - (12.0 * s).round() as i32;
    let mut spec = WindowSpec::popup(
        emberwick_core::app::ASSIST_OVERLAY_CLASS,
        "Assistent",
        RECT {
            left,
            top: bottom - ph,
            right: left + pw,
            bottom,
        },
    );
    spec.anchor = Anchor::BottomCenter;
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

    let hwnd = host.hwnd;
    let mut pill = Pill::new(Setup {
        ipc: Some(ipc),
        hwnd: Some(hwnd),
        config,
        opts: &opts,
        wake: wake.clone(),
        backend,
        history,
        images: Some(images),
        voice,
        wavs,
        monitor_scale: s,
        max_h,
        width,
    });
    let report = host.run(
        &mut pill,
        RunOptions {
            max_seconds: opts.max_seconds,
            no_activate: opts.no_activate,
            continuous: false,
        },
    );
    let writer = pill.shutdown();
    match report {
        Ok(r) => {
            info!(
                "Erstes Bild nach {:.0} ms, {} Bilder, {:.0} Hz",
                r.first_frame_ms, r.frame_count, r.refresh_hz
            );
            info!("Bildzeiten: {}", r.frames.report(r.refresh_hz));
            let series = [
                ("Szene update (CPU)", &pill.update_ms),
                ("Szene draw (CPU)", &pill.draw_ms),
                ("Bildabstand beim Zuhören", &pill.frame_ms[0]),
                ("Bildabstand beim Antworten", &pill.frame_ms[1]),
                ("Bildabstand sonst", &pill.frame_ms[2]),
            ];
            for (name, v) in series {
                if let Some((mean, p50, p95, p99, max)) = summary(v) {
                    info!(
                        "{name}: n {}, Mittel {mean:.2} ms, p50 {p50:.2}, p95 {p95:.2}, p99 {p99:.2}, max {max:.2}",
                        v.len()
                    );
                }
            }
            let mb = |b: usize| b as f64 / 1_048_576.0;
            for (name, m) in [
                ("erstes Bild", r.mem_first_frame),
                ("Spitze", r.mem_peak),
                ("Ende", r.mem_end),
            ] {
                info!(
                    "Speicher {name}: privat {:.1} MB, Arbeitsseiten {:.1} MB",
                    mb(m.private_bytes),
                    mb(m.working_set)
                );
            }
        }
        Err(e) => warn!("Fenster-Schleife fehlgeschlagen: {e}"),
    }
    drop(pill);
    if let Some(w) = writer {
        w.close(Duration::from_secs(2));
    }
    0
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
    let _ = std::thread::Builder::new()
        .name("emberwick-watchdog".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(seconds.max(0.5)));
            warn!("Watchdog: Prozess hängt, wird beendet");
            std::process::exit(3);
        });
}
