//! `--snapshot <dir> --image <png>`: renders scripted overlay states
//! offscreen (no window) in dark and light, for visual review.
//!
//! OCR runs once for real; its results are then replayed at fixed times so
//! every snapshot is deterministic. `text.txt` holds what Ctrl+A, Ctrl+C
//! would copy. A tooltip, which lives in a window of its own, is drawn where
//! it would appear. The `ocr-off` states show the overlay while text
//! recognition is turned off in the runtime.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use emberwick_core::config::Config;
use emberwick_core::error;
use emberwick_ocr::{
    LineBox, LineResult, OcrEngine, OcrEvent, OcrSession, PaddleConfig, PaddleOcr, SessionOptions,
};
use emberwick_ui::gfx::{Gfx, rect, snap, v2};
use emberwick_ui::host::{Offscreen, render_offscreen};
use emberwick_ui::theme::{AccentPalette, Mode, Theme};
use emberwick_ui::tooltip::{self, Bubble};

use super::scene::{At, Feed, OcrFeed, Overlay, Step};
use super::shot::{self, Pixels, Shot};
use super::text::{Bounds, Selection, TextModel};
use super::{Options, circle_steps, drag_steps, lasso_steps, wander_steps};

pub fn run(opts: &Options, dir: &Path) -> i32 {
    match render(opts, dir) {
        Ok(()) => 0,
        Err(e) => {
            error!("Snapshots fehlgeschlagen: {e}");
            1
        }
    }
}

type Error = Box<dyn std::error::Error>;

/// Name, time of the snapshot (s) and the scripted input.
type Scenario = (&'static str, f64, Vec<(f64, Step)>);

fn render(opts: &Options, dir: &Path) -> Result<(), Error> {
    let image = opts.image.as_ref().ok_or("--snapshot braucht --image")?;
    // The output folder named on the command line, for this run only.
    let _out = emberwick_core::files::grant_output_dir(dir)?;
    let gfx = Gfx::new()?;
    let px = shot::decode_png(image)?;
    let scale = opts.image_scale.unwrap_or(1.5);
    let dpi = 96.0 * scale;
    let (w, h) = (px.width as f32 / scale, px.height as f32 / scale);
    let mut log = String::new();
    let _ = writeln!(
        log,
        "image = {} ({}x{}), {w:.0}x{h:.0} DIP @ {dpi} dpi",
        image.display(),
        px.width,
        px.height
    );

    let (boxes, lines) = if opts.no_ocr {
        (Arc::from(Vec::new()), Vec::new())
    } else {
        recognize(&px, scale, &mut log)?
    };
    let mut model = TextModel::new(&boxes);
    model.apply(&lines);
    let feed = vec![(0.7, Feed::Boxes(boxes)), (1.0, Feed::Lines(lines))];

    // Circle a block of a few lines around 40 % of the reading order.
    let target = block_bounds(&model, 0.4, 4)
        .map(|b| {
            (
                v2((b.l + b.r) / 2.0 / scale, (b.t + b.b) / 2.0 / scale),
                b.width() / scale,
                b.height() / scale,
            )
        })
        .unwrap_or((v2(w * 0.4, h * 0.3), w * 0.2, h * 0.1));
    let (c, bw, bh) = target;
    let (rx, ry) = (bw * 0.6 + 14.0, bh * 0.68 + 14.0);
    let text_drag = || {
        drag_steps(
            1.4,
            0.35,
            At::Word {
                frac: 0.62,
                word: 0,
            },
            At::Word {
                frac: 0.68,
                word: usize::MAX,
            },
        )
    };
    // Starts on the first word of a line a quarter down the reading order.
    let wander = block_bounds(&model, 0.25, 1)
        .map(|b| v2(b.l / scale + 10.0, (b.t + b.b) / 2.0 / scale))
        .map(|start| wander_steps(1.3, 1.2, start))
        .unwrap_or_default();
    let mut copied = text_drag();
    copied.push((
        2.0,
        Step::Key {
            vk: u16::from(b'C'),
            ctrl: true,
        },
    ));
    let scenarios: Vec<Scenario> = vec![
        ("1-open", 0.3, Vec::new()),
        ("2-text-hints", 1.3, Vec::new()),
        ("3-lasso", 1.75, lasso_steps(1.3, 0.8, c, rx, ry)),
        ("4-region", 3.0, lasso_steps(1.3, 0.5, c, rx, ry)),
        ("5-text", 2.6, text_drag()),
        ("6-copied", 2.4, copied),
        (
            "7-select-all",
            2.4,
            vec![(
                1.4,
                Step::Key {
                    vk: u16::from(b'A'),
                    ctrl: true,
                },
            )],
        ),
        ("8-text-drag-down", 2.7, wander),
        // Slow circle that starts on text going down: the first move decides.
        (
            "9-circle-on-text",
            3.0,
            circle_steps(1.3, 1.2, c, bw * 0.35, bh * 0.7, 0.0),
        ),
        // Resting on the close button in the corner: its tooltip.
        (
            "10-close-tooltip",
            2.0,
            vec![(1.0, Step::Move(At::Abs(v2(w - 40.0, 40.0))))],
        ),
    ];
    // Without text: only circling, and the hint where to turn recognition on.
    let off: Vec<Scenario> = vec![
        ("11-ocr-off", 1.3, Vec::new()),
        ("12-ocr-off-region", 3.0, lasso_steps(1.3, 0.5, c, rx, ry)),
    ];
    let mut cfg = Config::default();
    cfg.runtime.ocr.enabled = false;
    let off_hint = emberwick_models::modules::off_hint(&cfg, "ocr");
    let all = scenarios
        .iter()
        .map(|s| (s, false))
        .chain(off.iter().map(|s| (s, true)));
    for mode in [Mode::Dark, Mode::Light] {
        let theme = Theme::new(mode, AccentPalette::DEFAULT);
        let suffix = if mode == Mode::Dark { "dark" } else { "light" };
        for ((name, at, script), ocr_off) in all.clone() {
            let t0 = Instant::now();
            let shot = Shot::from_pixels(&gfx, px.clone(), w)?;
            let (ocr, hint) = if ocr_off {
                (OcrFeed::Off, off_hint.clone())
            } else {
                (OcrFeed::Scripted(feed.clone()), None)
            };
            let mut scene = Overlay::new(shot, ocr, w, h, dpi)
                .with_off_hint(hint)
                .with_script(script.clone())
                .without_clipboard();
            let off = render_offscreen(&gfx, &mut scene, &theme, (w, h), dpi, *at, 60.0)?;
            draw_tooltip(&gfx, &theme, &off, dpi)?;
            let path = dir.join(format!("{name}-{suffix}.png"));
            gfx.save_png(&off.bitmap, &path.to_string_lossy(), None)?;
            let _ = writeln!(
                log,
                "{} at {at:.2} s: rendered in {} ms",
                path.display(),
                t0.elapsed().as_millis()
            );
        }
    }
    emberwick_core::files::write(dir.join("text.txt"), model.selected_text(&Selection::All))?;
    emberwick_core::files::write(dir.join("snapshots.txt"), log)?;
    Ok(())
}

/// Draws the tooltip of the last frame onto it, placed like the live popup
/// on a screen the size of the overlay.
fn draw_tooltip(gfx: &Gfx, theme: &Theme, off: &Offscreen, dpi: f32) -> Result<(), Error> {
    let Some(tip) = &off.tooltip else {
        return Ok(());
    };
    let scale = dpi / 96.0;
    let bubble = Bubble::new(gfx, &tooltip::text_format(gfx)?, &tip.text)?;
    let screen = rect(0.0, 0.0, off.client.0, off.client.1);
    let r = tooltip::place(tip.anchor, bubble.size(), screen, screen, tooltip::GAP);
    // SAFETY: drawing into our own offscreen target between BeginDraw/EndDraw.
    unsafe {
        gfx.dc.SetTarget(&off.bitmap);
        gfx.dc.SetDpi(dpi, dpi);
        gfx.dc.BeginDraw();
        let at = v2(snap(r.left, scale), snap(r.top, scale));
        bubble.draw(gfx, theme, at, scale);
        gfx.dc.EndDraw(None, None)?;
    }
    Ok(())
}

/// Runs OCR on the whole image and waits for every line.
fn recognize(
    px: &Pixels,
    scale: f32,
    log: &mut String,
) -> Result<(Arc<[LineBox]>, Vec<LineResult>), Error> {
    let cfg = PaddleConfig::from_models_dir(
        emberwick_core::paths::ort_dll(),
        emberwick_core::paths::models_dir(),
    );
    let t0 = Instant::now();
    let session = OcrSession::start(
        move || Ok(Box::new(PaddleOcr::new(&cfg)?) as Box<dyn OcrEngine>),
        SessionOptions { background: true },
        None,
    );
    let frame = emberwick_ocr::Frame::new(
        px.data.clone(),
        px.width,
        px.height,
        px.stride as usize,
        emberwick_ocr::PixelFormat::Bgra8,
    )?
    .with_dpi_scale(scale);
    session.detect(frame);
    let mut boxes = None;
    let mut lines = Vec::new();
    while let Ok(e) = session.events().recv() {
        match e {
            OcrEvent::Detected { boxes: b, .. } => {
                let _ = writeln!(
                    log,
                    "ocr: {} boxes after {} ms",
                    b.len(),
                    t0.elapsed().as_millis()
                );
                boxes = Some(b);
            }
            OcrEvent::Lines(l) => lines.extend(l),
            OcrEvent::Finished { .. } => {
                let _ = writeln!(log, "ocr: all lines after {} ms", t0.elapsed().as_millis());
                break;
            }
            OcrEvent::Failed(e) => return Err(e.into()),
            _ => {}
        }
    }
    Ok((boxes.ok_or("keine Textzeilen")?, lines))
}

/// Bounds of `n` consecutive text lines starting near `frac` of the reading order.
fn block_bounds(m: &TextModel, frac: f32, n: usize) -> Option<Bounds> {
    let start = (m.len() as f32 * frac) as usize;
    let ranks: Vec<usize> = (start..m.len())
        .filter(|&r| !m.words(r).is_empty())
        .take(n)
        .collect();
    ranks
        .iter()
        .map(|&r| m.line_bounds(r))
        .reduce(|a, b| a.union(&b))
}
