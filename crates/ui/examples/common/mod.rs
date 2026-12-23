//! Shared helpers for the examples: argument parsing, a privacy-safe fake
//! desktop for snapshots, and composing a window's content the way DWM
//! would (acrylic, border, shadow) so snapshots look like the live window.

#![allow(dead_code)]

use emberwick_ui::gfx::{Gfx, Rect, inflate, rect, rrect, snap, v2, xywh};
use emberwick_ui::metrics::{FrameStats, MemInfo, summary};
use emberwick_ui::text;
use emberwick_ui::theme::{AccentPalette, Color, Mode, Theme, rgba, with_alpha};
use emberwick_ui::tooltip::{self, Bubble, Tooltip};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::Result;

pub struct Args {
    pub snapshot: Option<String>,
    pub at: f64,
    pub theme: Option<Mode>,
    pub bench: bool,
    pub max_seconds: f64,
}

impl Args {
    pub fn parse() -> Self {
        let mut a = Args {
            snapshot: None,
            at: 1.0,
            theme: None,
            bench: false,
            max_seconds: 5.0,
        };
        let mut it = std::env::args().skip(1);
        while let Some(k) = it.next() {
            match k.as_str() {
                "--snapshot" => a.snapshot = it.next(),
                "--at" => a.at = it.next().and_then(|v| v.parse().ok()).unwrap_or(1.0),
                "--theme" => {
                    a.theme = match it.next().as_deref() {
                        Some("light") => Some(Mode::Light),
                        Some("dark") => Some(Mode::Dark),
                        _ => None,
                    }
                }
                "--bench" => a.bench = true,
                // Live runs never last longer than 5 s.
                "--max-seconds" => {
                    a.max_seconds = it
                        .next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(5.0_f64)
                        .min(5.0)
                }
                _ => {
                    eprintln!(
                        "usage: [--snapshot out/x.png --at SECONDS] [--theme dark|light] [--bench] [--max-seconds S]"
                    );
                    std::process::exit(2);
                }
            }
        }
        a
    }

    pub fn theme(&self) -> Theme {
        match self.theme {
            Some(m) => Theme::new(m, AccentPalette::system()),
            None => Theme::system(),
        }
    }
}

/// Hard stop: even if the UI thread hangs, the process and its topmost
/// window disappear (the user is working on this machine).
pub fn arm_watchdog(secs: f64) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs_f64(secs));
        eprintln!("watchdog: forced exit after {secs} s");
        std::process::exit(3);
    });
}

/// The folder of `path` (created if missing) is writable while the result lives.
pub fn ensure_parent(path: &str) -> Option<emberwick_core::files::UserFile> {
    use emberwick_core::files;
    files::init(files::Role::Tool);
    let dir = std::path::Path::new(path).parent()?;
    let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
    files::grant_output_dir(std::path::absolute(dir).ok()?).ok()
}

pub fn mb(v: usize) -> f64 {
    v as f64 / (1024.0 * 1024.0)
}

pub fn print_mem(label: &str, m: MemInfo) {
    println!(
        "  {label:<22} private {:>6.1} MB   working set {:>6.1} MB",
        mb(m.private_bytes),
        mb(m.working_set)
    );
}

pub fn print_frames(f: &FrameStats, hz: f64) {
    print!("{}", f.report(hz));
}

/// One line of statistics; `unit` follows every value ("ms", "").
pub fn print_series(label: &str, v: &[f32], unit: &str) {
    if let Some((mean, p50, p95, p99, max)) = summary(v) {
        println!(
            "  {label:<30} n {:>5}  mean {mean:>6.3}  p50 {p50:>6.3}  p95 {p95:>6.3}  p99 {p99:>6.3}  max {max:>6.3} {unit}",
            v.len()
        );
    }
}

fn draw_text(gfx: &Gfx, s: &str, fmt: &IDWriteTextFormat, x: f32, y: f32, w: f32, c: Color) {
    let wide: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        gfx.dc.DrawText(
            &wide,
            fmt,
            &rect(x, y, x + w, y + 400.0),
            gfx.solid(c),
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        )
    };
}

/// A plausible Windows 11 desktop (wallpaper, a browser window, a side
/// window, taskbar), so snapshots never contain the user's real screen.
pub fn synthetic_desktop(
    gfx: &Gfx,
    px_w: u32,
    px_h: u32,
    dpi: f32,
    mode: Mode,
) -> Result<ID2D1Bitmap1> {
    let bmp = gfx.create_target_bitmap(px_w, px_h, dpi)?;
    let w = px_w as f32 * 96.0 / dpi;
    let h = px_h as f32 * 96.0 / dpi;
    let dark = mode == Mode::Dark;
    let small = text::format(gfx, text::FONT_TEXT, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?;
    let h1 = text::format(gfx, text::FONT_DISPLAY, 30.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
    let h2 = text::format(gfx, text::FONT_DISPLAY, 20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
    let body = text::format(gfx, text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_NORMAL)?;
    unsafe { body.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)? };
    let bg = if dark {
        gfx.linear_gradient(
            v2(0.0, 0.0),
            v2(w, h),
            &[
                (0.0, rgba(0x0A1630, 1.0)),
                (0.55, rgba(0x173A75, 1.0)),
                (1.0, rgba(0x2B1650, 1.0)),
            ],
        )?
    } else {
        gfx.linear_gradient(
            v2(0.0, 0.0),
            v2(w, h),
            &[
                (0.0, rgba(0xC9DBF5, 1.0)),
                (0.55, rgba(0xE4EBF8, 1.0)),
                (1.0, rgba(0xF1DDEA, 1.0)),
            ],
        )?
    };
    let shadow_col = rgba(0, if dark { 0.6 } else { 0.25 });
    let win = rect(w * 0.055, h * 0.065, w * 0.64, h * 0.875);
    let side = rect(w * 0.68, h * 0.12, w * 0.94, h * 0.6);
    let (win_bg, win_title, txt, txt2, line) = if dark {
        (
            rgba(0x202020, 1.0),
            rgba(0x2B2B2B, 1.0),
            rgba(0xFFFFFF, 0.92),
            rgba(0xFFFFFF, 0.66),
            rgba(0xFFFFFF, 0.08),
        )
    } else {
        (
            rgba(0xFFFFFF, 1.0),
            rgba(0xF3F3F3, 1.0),
            rgba(0x1A1A1A, 1.0),
            rgba(0x000000, 0.6),
            rgba(0x000000, 0.08),
        )
    };
    let cx = win.left + 40.0;
    let photo = rect(cx, win.top + 400.0, cx + 380.0, win.top + 620.0);
    let sky = gfx.linear_gradient(
        v2(0.0, photo.top),
        v2(0.0, photo.bottom),
        &[
            (0.0, rgba(0x6FA8DC, 1.0)),
            (0.6, rgba(0xF6C7A8, 1.0)),
            (1.0, rgba(0x2F5D85, 1.0)),
        ],
    )?;
    let hill = gfx.path(|s| unsafe {
        s.BeginFigure(
            v2(photo.left, photo.bottom - 60.0),
            D2D1_FIGURE_BEGIN_FILLED,
        );
        for (fx, fy) in [
            (0.2, 0.45),
            (0.35, 0.6),
            (0.55, 0.35),
            (0.75, 0.55),
            (1.0, 0.4),
        ] {
            s.AddLine(v2(
                photo.left + (photo.right - photo.left) * fx,
                photo.top + (photo.bottom - photo.top) * fy,
            ));
        }
        s.AddLine(v2(photo.right, photo.bottom));
        s.AddLine(v2(photo.left, photo.bottom));
        s.EndFigure(D2D1_FIGURE_END_CLOSED);
    })?;
    let mut blobs = Vec::new();
    for (bx, by, br, col) in [
        (0.78, 0.35, 0.35, 0x3B7BFF),
        (0.9, 0.8, 0.3, 0x9B4DFF),
        (0.2, 0.9, 0.28, 0x00B4D8),
        (0.5, 0.95, 0.25, 0xFF7A59),
    ] {
        let a = if dark { 0.55 } else { 0.35 };
        blobs.push(gfx.radial_gradient(
            v2(w * bx, h * by),
            w * br,
            w * br,
            &[(0.0, rgba(col, a)), (1.0, rgba(col, 0.0))],
        )?);
    }
    unsafe {
        let dc = &gfx.dc;
        dc.SetTarget(&bmp);
        dc.SetDpi(dpi, dpi);
        dc.BeginDraw();
        let sh = gfx.make_shadow(
            win.right - win.left,
            win.bottom - win.top,
            8.0,
            18.0,
            shadow_col,
            dpi,
        )?;
        let sh2 = gfx.make_shadow(
            side.right - side.left,
            side.bottom - side.top,
            8.0,
            18.0,
            shadow_col,
            dpi,
        )?;
        dc.FillRectangle(&rect(0.0, 0.0, w, h), &bg);
        for b in &blobs {
            dc.FillRectangle(&rect(0.0, 0.0, w, h), b);
        }
        sh.draw(gfx, win, 8.0, 1.0);
        dc.FillRoundedRectangle(&rrect(win, 8.0), gfx.solid(win_bg));
        dc.FillRoundedRectangle(
            &rrect(rect(win.left, win.top, win.right, win.top + 84.0), 8.0),
            gfx.solid(win_title),
        );
        dc.FillRectangle(
            &rect(win.left, win.top + 76.0, win.right, win.top + 84.0),
            gfx.solid(win_title),
        );
        dc.FillRoundedRectangle(
            &rrect(
                rect(
                    win.left + 10.0,
                    win.top + 8.0,
                    win.left + 250.0,
                    win.top + 40.0,
                ),
                6.0,
            ),
            gfx.solid(win_bg),
        );
        draw_text(
            gfx,
            "Spitzbergen – Wikipedia",
            &small,
            win.left + 24.0,
            win.top + 16.0,
            400.0,
            txt,
        );
        dc.FillRoundedRectangle(
            &rrect(
                rect(
                    win.left + 90.0,
                    win.top + 46.0,
                    win.right - 90.0,
                    win.top + 76.0,
                ),
                15.0,
            ),
            gfx.solid(win_bg),
        );
        draw_text(
            gfx,
            "de.wikipedia.org/wiki/Spitzbergen",
            &small,
            win.left + 110.0,
            win.top + 53.0,
            600.0,
            txt2,
        );
        draw_text(gfx, "Spitzbergen", &h1, cx, win.top + 110.0, 600.0, txt);
        dc.FillRectangle(
            &rect(cx, win.top + 156.0, win.right - 40.0, win.top + 157.0),
            gfx.solid(line),
        );
        let para = "Spitzbergen ist die größte Insel des Svalbard-Archipels im Nordpolarmeer. Rund 60 Prozent der Fläche sind von Gletschern bedeckt. \
            Im Sommer geht die Sonne mehrere Wochen lang nicht unter, im Winter herrscht die Polarnacht.\n\nHauptort ist Longyearbyen mit etwa 2500 Einwohnern. \
            Früher prägte der Kohlebergbau die Insel, heute sind es Forschung und Tourismus.\n\nDie Tierwelt umfasst Eisbären, Polarfüchse, Rentiere und zahlreiche Seevögel.";
        draw_text(
            gfx,
            para,
            &body,
            cx,
            win.top + 176.0,
            win.right - 40.0 - cx,
            txt2,
        );
        dc.FillRoundedRectangle(&rrect(photo, 6.0), &sky);
        dc.FillGeometry(&hill, gfx.solid(rgba(0xFFFFFF, 0.85)), None::<&ID2D1Brush>);
        sh2.draw(gfx, side, 8.0, 1.0);
        dc.FillRoundedRectangle(&rrect(side, 8.0), gfx.solid(win_bg));
        draw_text(
            gfx,
            "Reiseplanung",
            &h2,
            side.left + 24.0,
            side.top + 22.0,
            300.0,
            txt,
        );
        for (i, it) in [
            "Flug nach Longyearbyen buchen",
            "Thermounterwäsche kaufen",
            "Bootstour Kongsfjord",
            "Kamera-Akkus laden",
        ]
        .iter()
        .enumerate()
        {
            let y = side.top + 72.0 + i as f32 * 40.0;
            gfx.stroke_rrect(
                rect(side.left + 24.0, y + 2.0, side.left + 40.0, y + 18.0),
                4.0,
                txt2,
                1.2,
            );
            draw_text(gfx, it, &body, side.left + 52.0, y, 300.0, txt);
        }
        dc.FillRectangle(
            &rect(0.0, h - 48.0, w, h),
            gfx.solid(if dark {
                rgba(0x1C1C1C, 0.92)
            } else {
                rgba(0xF3F3F3, 0.92)
            }),
        );
        dc.FillRectangle(&rect(0.0, h - 48.0, w, h - 47.0), gfx.solid(line));
        let icons = [0x0078D4, 0xF7B500, 0x2DB84D, 0xE8453C, 0x7A5AF8, 0x00A4EF];
        let start = w / 2.0 - icons.len() as f32 * 22.0;
        for (i, c) in icons.iter().enumerate() {
            let x = start + i as f32 * 44.0;
            dc.FillRoundedRectangle(
                &rrect(rect(x + 10.0, h - 38.0, x + 34.0, h - 14.0), 6.0),
                gfx.solid(rgba(*c, 1.0)),
            );
        }
        draw_text(gfx, "14:32", &small, w - 90.0, h - 42.0, 100.0, txt);
        draw_text(gfx, "21.12.2026", &small, w - 90.0, h - 24.0, 100.0, txt);
        dc.EndDraw(None, None)?;
    }
    Ok(bmp)
}

/// Composes a popup's content over a patch of the fake desktop the way DWM
/// shows it live: shadow, acrylic (blur + tint + noise), content, 1 px border.
/// `place` positions the window inside the desktop (DIPs).
#[allow(clippy::too_many_arguments)]
pub fn compose_popup(
    gfx: &Gfx,
    theme: &Theme,
    desktop: &ID2D1Bitmap1,
    content: &ID2D1Bitmap1,
    client: (f32, f32),
    place: Rect,
    margin: f32,
    dpi: f32,
    path: &str,
) -> Result<()> {
    let scale = dpi / 96.0;
    let (cw, ch) = (client.0 + 2.0 * margin, client.1 + 2.0 * margin);
    let canvas = gfx.create_target_bitmap(
        (cw * scale).round() as u32,
        (ch * scale).round() as u32,
        dpi,
    )?;
    let win = xywh(margin, margin, client.0, client.1);
    let src = rect(
        place.left - margin,
        place.top - margin,
        place.left - margin + cw,
        place.top - margin + ch,
    );
    let noise = gfx.noise_brush(dpi)?;
    let blur = gfx.gaussian_blur(30.0, true)?;
    unsafe {
        let dc = &gfx.dc;
        dc.SetTarget(&canvas);
        dc.SetDpi(dpi, dpi);
        dc.BeginDraw();
        let shadow = gfx.make_shadow(client.0, client.1, 8.0, 18.0, theme.shadow, dpi)?;
        dc.DrawBitmap(
            desktop,
            Some(&rect(0.0, 0.0, cw, ch)),
            1.0,
            D2D1_INTERPOLATION_MODE_LINEAR,
            Some(&src),
            None,
        );
        shadow.draw(gfx, win, 8.0, 1.0);
        gfx.push_rounded_layer(win, 8.0, 1.0)?;
        blur.SetInput(0, desktop, true);
        let img = blur.GetOutput()?;
        let s = D2D_RECT_F {
            left: place.left,
            top: place.top,
            right: place.left + client.0,
            bottom: place.top + client.1,
        };
        dc.DrawImage(
            &img,
            Some(&v2(win.left, win.top)),
            Some(&s),
            D2D1_INTERPOLATION_MODE_LINEAR,
            D2D1_COMPOSITE_MODE_SOURCE_OVER,
        );
        dc.FillRectangle(
            &win,
            gfx.solid(with_alpha(theme.acrylic.tint, theme.acrylic.tint_opacity)),
        );
        noise.SetOpacity(theme.acrylic.noise_opacity);
        dc.FillRectangle(&win, &noise);
        dc.DrawBitmap(
            content,
            Some(&win),
            1.0,
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            Some(&xywh(0.0, 0.0, client.0, client.1)),
            None,
        );
        gfx.pop_layer();
        // DWM's 1 px border of rounded windows.
        let border = if theme.is_dark() {
            rgba(0xFFFFFF, 0.10)
        } else {
            rgba(0x000000, 0.10)
        };
        gfx.stroke_rrect(inflate(win, 1.0), 9.0, border, 1.0);
        dc.EndDraw(None, None)?;
    }
    let _out = ensure_parent(path);
    gfx.save_png(&canvas, path, None)
}

/// Content on an opaque background (normal windows).
/// Saves `content` over a solid background, with the tooltip of the last
/// frame drawn where the live popup would place it (inside the window here).
pub fn save_on_background(
    gfx: &Gfx,
    content: &ID2D1Bitmap1,
    client: (f32, f32),
    bg: Color,
    tip: Option<(&Tooltip, &Theme)>,
    dpi: f32,
    path: &str,
) -> Result<()> {
    let scale = dpi / 96.0;
    let canvas = gfx.create_target_bitmap(
        (client.0 * scale).round() as u32,
        (client.1 * scale).round() as u32,
        dpi,
    )?;
    unsafe {
        let dc = &gfx.dc;
        dc.SetTarget(&canvas);
        dc.SetDpi(dpi, dpi);
        dc.BeginDraw();
        dc.Clear(Some(&bg));
        let r = xywh(0.0, 0.0, client.0, client.1);
        dc.DrawBitmap(
            content,
            Some(&r),
            1.0,
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            Some(&r),
            None,
        );
        if let Some((t, theme)) = tip {
            let bubble = Bubble::new(gfx, &tooltip::text_format(gfx)?, &t.text)?;
            let at = tooltip::place(t.anchor, bubble.size(), r, r, tooltip::GAP);
            let at = v2(snap(at.left, scale), snap(at.top, scale));
            bubble.draw(gfx, theme, at, scale);
        }
        dc.EndDraw(None, None)?;
    }
    let _out = ensure_parent(path);
    gfx.save_png(&canvas, path, None)
}
