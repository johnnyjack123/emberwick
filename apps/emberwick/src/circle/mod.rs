//! Screen search worker (`emberwick.exe --circle`): capture, glowing overlay,
//! circling, OCR text selection, Google Lens and the hand-off to the
//! assistant.
//!
//! Debug options (read from the command line next to `--circle`):
//! - `--image <png>`: show this image instead of capturing the screen.
//! - `--image-scale <f>`: text scale of that image for OCR (default: image
//!   pixels per overlay DIP).
//! - `--demo`: replay a scripted session (circle, select text, Ctrl+A, Esc);
//!   real pointer input is ignored. `--demo-copy` adds Ctrl+C.
//! - `--no-activate`, `--max-seconds <s>` (with a watchdog), `--no-ocr`,
//!   `--theme dark|light`.
//! - `--report <file>`: write timings and memory to a text file.
//! - `--snapshot <dir>` (with `--image`): render scripted states offscreen
//!   to PNGs in dark and light, no window.

mod gesture;
mod handoff;

pub use handoff::text_search_url;
mod scene;
mod shot;
mod snapshot;
mod text;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use emberwick_core::config::{Config, LensHandoff};
use emberwick_core::files;
use emberwick_core::ipc::Command;
use emberwick_core::{error, info, warn};
use emberwick_net::image::{ImageLimits, encode_bgra};
use emberwick_net::lens::{self, LensMode, LensOptions};
use emberwick_ocr::{OcrEngine, OcrSession, PaddleConfig, PaddleOcr, SessionOptions};
use emberwick_ui::acrylic::{Backdrop, Corners};
use emberwick_ui::capture::CaptureError;
use emberwick_ui::gfx::{Gfx, v2};
use emberwick_ui::host::{Host, RunOptions, RunReport, WindowSpec};
use emberwick_ui::metrics::{MemInfo, mem_info, ms_since_process_start};
use emberwick_ui::theme::{AccentPalette, Mode, Theme};
use emberwick_ui::window;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows_numerics::Vector2;

use crate::worker::Ipc;
use scene::{At, OcrFeed, Outcome, Overlay, Step};
use shot::Shot;

const WINDOW_CLASS: &str = emberwick_core::app::CIRCLE_OVERLAY_CLASS;

#[derive(Default, Debug)]
struct Options {
    image: Option<PathBuf>,
    image_scale: Option<f32>,
    demo: bool,
    demo_copy: bool,
    no_activate: bool,
    max_seconds: Option<f64>,
    no_ocr: bool,
    theme: Option<Mode>,
    report: Option<PathBuf>,
    snapshot: Option<PathBuf>,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut o = Options::default();
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--image" => o.image = it.next().map(PathBuf::from),
                "--image-scale" => o.image_scale = it.next().and_then(|v| v.parse().ok()),
                "--demo" => o.demo = true,
                "--demo-copy" => {
                    o.demo = true;
                    o.demo_copy = true;
                }
                "--no-activate" => o.no_activate = true,
                "--max-seconds" => o.max_seconds = it.next().and_then(|v| v.parse().ok()),
                "--no-ocr" => o.no_ocr = true,
                "--theme" => {
                    o.theme = match it.next().as_deref() {
                        Some("dark") => Some(Mode::Dark),
                        Some("light") => Some(Mode::Light),
                        _ => None,
                    }
                }
                "--report" => o.report = it.next().map(PathBuf::from),
                "--snapshot" => o.snapshot = it.next().map(PathBuf::from),
                _ => {}
            }
        }
        if o.demo && o.max_seconds.is_none() {
            o.max_seconds = Some(5.0);
        }
        o
    }
}

pub fn run(ipc: &Ipc, via: &str) -> i32 {
    let opts = Options::parse(std::env::args().skip(1));
    // `--image` (a development flag) names a file outside the worker's folders.
    let _image = match opts.image.as_ref().map(files::grant_read).transpose() {
        Ok(g) => g,
        Err(e) => {
            error!("Bild nicht lesbar: {e}");
            return 1;
        }
    };
    if let Some(dir) = &opts.snapshot {
        return snapshot::run(&opts, dir);
    }
    match live(ipc, via, &opts) {
        Ok(code) => code,
        Err(e) => {
            error!("Bildschirmsuche fehlgeschlagen: {e}");
            1
        }
    }
}

/// Ends the process if a debug run hangs (time limit + grace period).
fn arm_watchdog(seconds: f64) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
        warn!("Watchdog: Overlay hängt, Prozess wird beendet");
        std::process::exit(3);
    });
}

fn start_ocr(cfg: &Config, waker: Arc<OnceLock<emberwick_ui::host::Waker>>) -> OcrFeed {
    if cfg.ocr.engine != emberwick_core::config::OcrEngineKind::Paddle {
        warn!("Windows-Texterkennung ist noch nicht eingebaut, verwende PaddleOCR");
    }
    let mut paddle = PaddleConfig::from_models_dir(
        emberwick_core::paths::ort_dll(),
        emberwick_core::paths::models_dir(),
    );
    paddle.rec.charset = match cfg.ocr.charset {
        emberwick_core::config::Charset::Latin => emberwick_ocr::Charset::Latin,
        emberwick_core::config::Charset::Full => emberwick_ocr::Charset::All,
    };
    if !files::is_file(&paddle.det_model) || !files::is_file(&paddle.ort_dylib) {
        warn!("Texterkennung nicht verfügbar: Modelle oder ONNX Runtime fehlen");
        return OcrFeed::Off;
    }
    // OCR and the overlay compete for the same cores right after start;
    // the user waits on both, so neither may be parked on efficiency cores.
    emberwick_ocr::power::opt_out_of_power_throttling();
    let session = OcrSession::start(
        move || Ok(Box::new(PaddleOcr::new(&paddle)?) as Box<dyn OcrEngine>),
        SessionOptions { background: true },
        Some(Box::new(move || {
            if let Some(w) = waker.get() {
                w.wake();
            }
        })),
    );
    OcrFeed::Live(session)
}

fn live(ipc: &Ipc, via: &str, opts: &Options) -> windows::core::Result<i32> {
    window::init_process();
    // While the overlay opens, ONNX Runtime fills every core with
    // normal-priority threads (detection 8, recognition 3 x 4). A frame needs
    // only a few ms of this thread, but it needs them before the next vsync.
    // SAFETY: plain call on the current thread's pseudo-handle.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    if let Some(s) = opts.max_seconds {
        arm_watchdog(s + 3.0);
    }
    let loaded = Config::load();
    for p in &loaded.problems {
        warn!("Einstellung ignoriert: {p}");
    }
    emberwick_core::i18n::init(&loaded.config);
    let cfg = loaded.config;
    let waker_slot: Arc<OnceLock<emberwick_ui::host::Waker>> = Arc::new(OnceLock::new());
    // Turned off in the runtime means off here too (B9). The settings are loaded
    // already, so the first frame waits for nothing.
    let ocr_off = emberwick_models::modules::off_hint(&cfg, "ocr");
    let ocr = if ocr_off.is_some() {
        info!("Texterkennung ist in der Laufzeit-Verwaltung ausgeschaltet, Overlay ohne Text");
        OcrFeed::Off
    } else if opts.no_ocr {
        OcrFeed::Off
    } else {
        start_ocr(&cfg, waker_slot.clone())
    };
    let ms_ocr_started = ms_since_process_start();

    let mon = window::monitor_at_cursor();
    let gfx = Gfx::new()?;
    let ms_gfx = ms_since_process_start();
    let scale = mon.scale();
    let (pw, ph) = (
        mon.rect.right - mon.rect.left,
        mon.rect.bottom - mon.rect.top,
    );
    let (w, h) = (pw as f32 / scale, ph as f32 / scale);
    let shot = match &opts.image {
        Some(p) => Shot::from_png(&gfx, p, w)?,
        None => match Shot::capture(&gfx, &mon) {
            Ok((s, t)) => {
                info!(
                    "Bildschirm aufgenommen in {:.1} ms ({} Versuche)",
                    t.total_ms, t.attempts
                );
                s
            }
            Err(CaptureError::AccessDenied) => {
                info!("Bildschirm ist gesperrt (gesicherter Desktop), Overlay entfällt");
                return Ok(0);
            }
            Err(e) => {
                error!("{e}");
                return Ok(1);
            }
        },
    };
    let ms_shot = ms_since_process_start();
    let mem_shot = mem_info();
    let theme = match opts.theme {
        Some(m) => Theme::new(m, AccentPalette::system()),
        None => Theme::system(),
    };
    let mut spec = WindowSpec::popup(WINDOW_CLASS, emberwick_core::app::DISPLAY_NAME, mon.rect);
    spec.backdrop = Backdrop::None;
    spec.corners = Corners::Square;
    spec.no_activate = opts.no_activate;
    let mut host = Host::new(&gfx, &spec, theme)?;
    let _ = waker_slot.set(host.waker());
    let waker = host.waker();
    ipc.on_command(move || waker.wake());
    let ms_window = ms_since_process_start();

    let mut scene = Overlay::new(shot, ocr, w, h, mon.dpi as f32)
        .with_ipc(ipc)
        .with_off_hint(ocr_off)
        .with_ask(cfg.assistant.enabled);
    if let Some(s) = opts.image_scale {
        scene = scene.with_ocr_scale(s);
    }
    if opts.demo {
        scene = scene.with_script(demo_script(w, h, opts.demo_copy));
    }
    let report = host.run(
        &mut scene,
        RunOptions {
            max_seconds: opts.max_seconds,
            no_activate: opts.no_activate,
            continuous: false,
        },
    )?;
    drop(host);
    let (mut shot, outcome, stats) = scene.into_parts();

    info!(
        "Overlay: erstes Bild nach {:.0} ms, Textzeilen nach {}, Auswahl lesbar nach {}",
        report.first_frame_ms,
        fmt_ms(stats.boxes_ms),
        match (stats.region_request_ms, stats.region_done_ms) {
            (Some(a), Some(b)) => format!("{:.0} ms", b - a),
            _ => "–".into(),
        }
    );
    if let Some(path) = &opts.report {
        let mut r = String::new();
        let _ = writeln!(r, "via = {via}");
        let _ = writeln!(r, "monitor = {}x{} px, scale {scale}", pw, ph);
        let _ = writeln!(r, "ocr_started_ms = {ms_ocr_started:.1}");
        let _ = writeln!(r, "gfx_ready_ms = {ms_gfx:.1}");
        let _ = writeln!(r, "shot_ready_ms = {ms_shot:.1}");
        let _ = writeln!(r, "window_ready_ms = {ms_window:.1}");
        write_report(&mut r, &report, &stats, &mem_shot);
        if let Err(e) = files::write_user_file(path, r) {
            warn!("Messbericht nicht geschrieben: {e}");
        }
    }

    if let Some(o) = outcome {
        carry_out(o, &gfx, &mut shot, &cfg, ipc);
    }
    Ok(0)
}

fn fmt_ms(v: Option<f64>) -> String {
    v.map_or_else(|| "–".into(), |v| format!("{v:.0} ms"))
}

fn write_report(r: &mut String, report: &RunReport, stats: &scene::Stats, mem_shot: &MemInfo) {
    let mb = |v: usize| v as f64 / 1048576.0;
    let mem = |m: &MemInfo| {
        format!(
            "private {:.1} MB, working set {:.1} MB",
            mb(m.private_bytes),
            mb(m.working_set)
        )
    };
    let opt = |v: Option<f64>| v.map_or_else(|| "-".into(), |v| format!("{v:.1}"));
    let _ = writeln!(r, "first_present_ms = {:.1}", report.first_present_ms);
    let _ = writeln!(r, "first_frame_ms = {:.1}", report.first_frame_ms);
    let _ = writeln!(r, "ocr_load_ms = {}", opt(stats.ocr_load_ms));
    let _ = writeln!(r, "ocr_ready_ms = {}", opt(stats.ocr_ready_ms));
    let _ = writeln!(r, "readback_ms = {}", opt(stats.readback_ms));
    let _ = writeln!(
        r,
        "detect_submitted_ms = {}",
        opt(stats.detect_submitted_ms)
    );
    let _ = writeln!(
        r,
        "boxes_ms = {} ({} lines)",
        opt(stats.boxes_ms),
        stats.boxes
    );
    let _ = writeln!(r, "region_request_ms = {}", opt(stats.region_request_ms));
    let _ = writeln!(r, "region_done_ms = {}", opt(stats.region_done_ms));
    if let (Some(a), Some(b)) = (stats.region_request_ms, stats.region_done_ms) {
        let _ = writeln!(r, "region_readable_after_ms = {:.1}", b - a);
    }
    let _ = writeln!(r, "all_read_ms = {}", opt(stats.all_read_ms));
    let _ = writeln!(r, "mem_after_shot = {}", mem(mem_shot));
    let _ = writeln!(r, "mem_first_frame = {}", mem(&report.mem_first_frame));
    let _ = writeln!(r, "mem_peak = {}", mem(&report.mem_peak));
    let _ = writeln!(r, "mem_end = {}", mem(&report.mem_end));
    let _ = writeln!(
        r,
        "peak_private_process = {:.1} MB",
        mb(report.mem_end.peak_private_bytes)
    );
    let _ = writeln!(r, "frames = {}", report.frame_count);
    if let Some(n) = report.display_refreshes {
        let rate = n as f64 / report.run_seconds.max(1e-3);
        let _ = writeln!(
            r,
            "display_refreshes = {n} in {:.2} s ({rate:.1}/s)",
            report.run_seconds
        );
        // Off or locked, DWM counts about one refresh per second; a dynamic
        // refresh rate never drops anywhere near this low.
        if rate < 20.0 {
            let _ = writeln!(
                r,
                "WARNING: display off or session locked (DWM throttled): \
                 first_frame_ms and frame_stats are not meaningful"
            );
        }
    }
    let _ = writeln!(
        r,
        "frame_stats = {}",
        report.frames.report(report.refresh_hz)
    );
}

/// Executes the chosen action once the overlay is gone, so the browser or
/// the assistant comes up on the real desktop.
fn carry_out(o: Outcome, gfx: &Gfx, shot: &mut Shot, cfg: &Config, ipc: &Ipc) {
    match o {
        Outcome::Lens(r) => {
            let px = match shot.ensure_pixels(gfx) {
                Ok(p) => p,
                Err(e) => {
                    error!("Ausschnitt nicht lesbar: {e}");
                    return;
                }
            };
            let img = match encode_bgra(
                px.crop_slice(r),
                r.width(),
                r.height(),
                px.stride,
                &ImageLimits::LENS,
            ) {
                Ok(i) => i,
                Err(e) => {
                    error!("Ausschnitt nicht kodierbar: {e}");
                    return;
                }
            };
            let mode = match cfg.circle.lens_handoff {
                LensHandoff::File => LensMode::File,
                LensHandoff::Server => LensMode::Server,
            };
            match lens::open_with(
                &img,
                &LensOptions {
                    mode,
                    ..Default::default()
                },
            ) {
                Ok(handoff) => {
                    info!("Google Lens geöffnet ({:?})", handoff.mode());
                    // The server must outlive us until the browser fetched the page.
                    if !handoff.wait() {
                        warn!("Browser hat die Lens-Seite nicht abgeholt");
                    }
                }
                Err(e) => error!("Google Lens konnte nicht geöffnet werden: {e}"),
            }
        }
        Outcome::OpenRuntime(hint) => {
            let _ = crate::manager::open(hint.module);
        }
        Outcome::TextSearch(t) => match handoff::text_search_url(&t) {
            Some(url) if emberwick_ui::clipboard::open_url(&url) => info!("Websuche geöffnet"),
            _ => warn!("Websuche konnte nicht geöffnet werden"),
        },
        Outcome::Ask { crop, text } => {
            let crop = crop.and_then(|r| match shot.ensure_pixels(gfx) {
                Ok(px) => Some(handoff::Crop {
                    width: r.width(),
                    height: r.height(),
                    bgra: px.crop_tight(r),
                }),
                Err(e) => {
                    warn!("Ausschnitt nicht lesbar: {e}");
                    None
                }
            });
            let dir = emberwick_core::paths::handoff_dir();
            if let Err(e) = handoff::write_assist(&dir, crop.as_ref(), text.as_deref()) {
                error!("Übergabe an den Assistenten fehlgeschlagen: {e}");
                return;
            }
            match ipc.send_to_daemon(Command::AskAbout) {
                Ok(()) => info!("Auswahl an den Assistenten übergeben"),
                Err(e) => warn!("Assistent nicht erreichbar: {e}"),
            }
        }
    }
}

/// Scripted pointer path around an ellipse, slightly wobbly like a hand,
/// overshooting the start a little like a real circling motion.
fn lasso_steps(t0: f64, dur: f64, c: Vector2, rx: f32, ry: f32) -> Vec<(f64, Step)> {
    circle_steps(t0, dur, c, rx, ry, -2.2)
}

/// A slightly overlapping hand-drawn ellipse starting at angle `from`
/// (radians, 0 = rightmost point, moving down first).
fn circle_steps(t0: f64, dur: f64, c: Vector2, rx: f32, ry: f32, from: f32) -> Vec<(f64, Step)> {
    let n = 120;
    let mut out = Vec::with_capacity(n + 2);
    let p = |i: usize| {
        let u = i as f32 / n as f32;
        let a = from + u * std::f32::consts::TAU * 1.08;
        let wob = 1.0 + 0.04 * (u * 17.0).sin();
        tremor(i, v2(c.x + rx * wob * a.cos(), c.y + ry * wob * a.sin()))
    };
    out.push((t0, Step::Down(At::Abs(p(0)), 1)));
    for i in 1..=n {
        out.push((t0 + dur * i as f64 / n as f64, Step::Move(At::Abs(p(i)))));
    }
    out.push((t0 + dur + 0.01, Step::Up(At::Abs(p(n)))));
    out
}

/// A slow text drag that wanders: along the line, then far down and back to
/// the left. It has to stay a text selection that grows line by line.
fn wander_steps(t0: f64, dur: f64, start: Vector2) -> Vec<(f64, Step)> {
    let n = 90;
    let mut out = Vec::with_capacity(n + 2);
    let p = |i: usize| {
        let u = i as f32 / n as f32;
        let (dx, dy) = if u < 0.2 {
            (u / 0.2 * 140.0, 0.0)
        } else {
            let v = (u - 0.2) / 0.8;
            (140.0 - v * 200.0, v * 320.0)
        };
        tremor(i, v2(start.x + dx, start.y + dy))
    };
    out.push((t0, Step::Down(At::Abs(p(0)), 1)));
    for i in 1..=n {
        out.push((t0 + dur * i as f64 / n as f64, Step::Move(At::Abs(p(i)))));
    }
    out.push((t0 + dur + 0.01, Step::Up(At::Abs(p(n)))));
    out
}

/// Hand tremor of about one DIP (slow wobble plus some faster shake),
/// rounded to whole pixels at 150 % like real pointer input; deterministic
/// so snapshots repeat.
fn tremor(i: usize, p: Vector2) -> Vector2 {
    let t = i as f32;
    let q = |v: f32| (v * 1.5).round() / 1.5;
    v2(
        q(p.x + 0.8 * (t * 0.7).sin() + 0.5 * (t * 2.9 + 1.0).sin()),
        q(p.y + 0.8 * (t * 0.9 + 2.0).sin() + 0.5 * (t * 3.7).sin()),
    )
}

fn drag_steps(t0: f64, dur: f64, from: At, to: At) -> Vec<(f64, Step)> {
    vec![
        (t0, Step::Down(from, 1)),
        (t0 + dur * 0.5, Step::Move(to)),
        (t0 + dur, Step::Move(to)),
        (t0 + dur + 0.01, Step::Up(to)),
    ]
}

/// The live `--demo`: circle something early (before OCR is done, so the
/// region goes first), then select text, select all, and close.
fn demo_script(w: f32, h: f32, copy: bool) -> Vec<(f64, Step)> {
    let mut s = lasso_steps(0.9, 0.5, v2(w * 0.42, h * 0.32), w * 0.14, h * 0.07);
    s.extend(drag_steps(
        2.4,
        0.35,
        At::Word { frac: 0.5, word: 0 },
        At::Word {
            frac: 0.56,
            word: usize::MAX,
        },
    ));
    s.push((
        3.2,
        Step::Key {
            vk: u16::from(b'A'),
            ctrl: true,
        },
    ));
    if copy {
        s.push((
            3.6,
            Step::Key {
                vk: u16::from(b'C'),
                ctrl: true,
            },
        ));
    }
    s.push((
        4.4,
        Step::Key {
            vk: 0x1B,
            ctrl: false,
        },
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_debug_options() {
        let o = Options::parse(
            [
                "--circle",
                "--image",
                "a.png",
                "--demo",
                "--theme",
                "light",
                "--image-scale",
                "1.5",
            ]
            .map(String::from),
        );
        assert_eq!(o.image, Some(PathBuf::from("a.png")));
        assert!(o.demo && !o.demo_copy);
        assert_eq!(o.max_seconds, Some(5.0), "demos always end on their own");
        assert_eq!(o.theme, Some(Mode::Light));
        assert_eq!(o.image_scale, Some(1.5));
        let o = Options::parse(["--max-seconds", "2", "--demo-copy"].map(String::from));
        assert_eq!(o.max_seconds, Some(2.0));
        assert!(o.demo_copy);
    }

    #[test]
    fn demo_script_is_ordered() {
        let s = demo_script(1600.0, 1000.0, true);
        assert!(s.windows(2).all(|p| p[0].0 <= p[1].0));
        assert!(matches!(s.last(), Some((_, Step::Key { vk: 0x1B, .. }))));
    }

    fn path(steps: Vec<(f64, Step)>) -> Vec<Vector2> {
        steps
            .into_iter()
            .filter_map(|(_, s)| match s {
                Step::Down(At::Abs(p), _) | Step::Move(At::Abs(p)) => Some(p),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn scripted_gestures_read_as_what_they_are() {
        // Along a line, then sharply down and back left: a text drag, despite
        // its corner and the tremor.
        let wander = path(wander_steps(0.0, 1.0, v2(300.0, 200.0)));
        for end in 2..wander.len() {
            assert!(
                !gesture::is_circling(&wander[..end]),
                "circling after {end} points"
            );
        }
        // The tremor does not hide a circle either.
        let lasso = path(lasso_steps(0.0, 1.0, v2(500.0, 400.0), 140.0, 90.0));
        assert!(gesture::is_circling(&lasso));
    }
}
