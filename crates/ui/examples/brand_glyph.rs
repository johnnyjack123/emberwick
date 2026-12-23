//! The brand glyph (`emberwick_ui::brand::Flame`) rendered offscreen, at the sizes the
//! overlay (r = 8 DIP) and the pill (r = 9 DIP) use, on light and dark acrylic.
//!
//! ```text
//! cargo run -p emberwick-ui --release --example brand_glyph                  writes out/brand_glyph.png
//! cargo run -p emberwick-ui --release --example brand_glyph -- out/x.png
//! ```
//!
//! One band per theme, top to bottom:
//! 1. still: overlay and pill size at 100, 125, 150, 175 and 200 %, one large flame, and
//!    the pill size at 175 % enlarged 4x without smoothing;
//! 2. busy at the pill size at 175 %, t = 0, 0.1 … 1.5 s: one rise of the glow (1.2 s),
//!    then its rest;
//! 3. the same at the overlay size at 100 %;
//! 4. larger, while busy eases in from 0 to 1 and t runs on (0.16 s per frame).

use emberwick_ui::brand::Flame;
use emberwick_ui::gfx::{Gfx, rect, v2};
use emberwick_ui::theme::{AccentPalette, Color, Mode, Theme};
use windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::core::Result;

const SCALES: [f32; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];
const OVERLAY_R: f32 = 8.0;
const PILL_R: f32 = 9.0;
const TARGET_SCALE: f32 = 1.75;
const LARGE_R: f32 = 48.0;
const STRIP_FRAMES: usize = 16;
const STRIP_DT: f32 = 0.1;
const EASE_R: f32 = 28.0;
const EASE_FRAMES: usize = 10;
const EASE_DT: f32 = 0.16;
const ZOOM: f32 = 4.0;
const W: f32 = 780.0;
/// Row heights of one band: still, pill strip, overlay strip, ease-in strip.
const ROWS: [f32; 4] = [156.0, 48.0, 32.0, 76.0];
const GAP: f32 = 12.0;

/// The still pill glyph at the target scale in a bitmap of its own, to enlarge it pixel by pixel.
fn tile(gfx: &Gfx, flame: &Flame, bg: Color) -> Result<ID2D1Bitmap1> {
    let r = PILL_R * TARGET_SCALE;
    let side = (2.0 * r).ceil() + 4.0;
    let bmp = gfx.create_target_bitmap(side as u32, side as u32, 96.0)?;
    // SAFETY: plain drawing into our own bitmap.
    unsafe {
        gfx.dc.SetTarget(&bmp);
        gfx.dc.SetDpi(96.0, 96.0);
        gfx.dc.BeginDraw();
        gfx.dc.Clear(Some(&bg));
        flame.draw(gfx, v2(side / 2.0, side / 2.0), r, 1.0, 0.0, 0.0);
        gfx.dc.EndDraw(None, None)?;
    }
    Ok(bmp)
}

fn main() -> Result<()> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "out/brand_glyph.png".to_string());
    // The output folder (created if missing) is the only one this example may write.
    use emberwick_core::files;
    files::init(files::Role::Tool);
    let dir = std::path::Path::new(&path).parent().filter(|d| !d.as_os_str().is_empty());
    let _out = files::grant_output_dir(std::path::absolute(dir.unwrap_or(std::path::Path::new(".")))?)
        .map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string()))?;
    let gfx = Gfx::new()?;
    let flame = Flame::new(&gfx)?;
    let modes = [Mode::Light, Mode::Dark];
    let backgrounds: Vec<Color> = modes
        .iter()
        .map(|&m| Theme::new(m, AccentPalette::DEFAULT).acrylic.fallback)
        .collect();
    let tiles = backgrounds
        .iter()
        .map(|&bg| tile(&gfx, &flame, bg))
        .collect::<Result<Vec<_>>>()?;

    let band: f32 = ROWS.iter().sum();
    let target = gfx.create_target_bitmap(W as u32, (band * modes.len() as f32) as u32, 96.0)?;
    // SAFETY: drawing into our own target between BeginDraw and EndDraw.
    unsafe {
        gfx.dc.SetTarget(&target);
        gfx.dc.SetDpi(96.0, 96.0);
        gfx.dc.BeginDraw();
    }
    for (i, (&bg, tile)) in backgrounds.iter().zip(&tiles).enumerate() {
        let top = i as f32 * band;
        gfx.fill_rect(rect(0.0, top, W, top + band), bg);
        let mids: Vec<f32> = ROWS
            .iter()
            .scan(top, |y, &h| {
                let mid = *y + h / 2.0;
                *y += h;
                Some(mid)
            })
            .collect();
        // Places one flame after another along a row.
        let put = |mid: f32, r: f32, busy: f32, t: f32, x: &mut f32| {
            flame.draw(&gfx, v2(*x + r, mid), r, 1.0, busy, t);
            *x += 2.0 * r + GAP;
        };

        let mut x = 2.0 * GAP;
        for s in SCALES {
            put(mids[0], OVERLAY_R * s, 0.0, 0.0, &mut x);
            put(mids[0], PILL_R * s, 0.0, 0.0, &mut x);
        }
        x += GAP;
        put(mids[0], LARGE_R, 0.0, 0.0, &mut x);
        x += GAP;
        // SAFETY: `tile` is a finished bitmap, not the current target.
        unsafe {
            let size = tile.GetPixelSize();
            let (w, h) = (size.width as f32 * ZOOM, size.height as f32 * ZOOM);
            gfx.dc.DrawBitmap(
                tile,
                Some(&rect(x, mids[0] - h / 2.0, x + w, mids[0] + h / 2.0)),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
                None,
            );
        }

        for (row, r) in [(1, PILL_R * TARGET_SCALE), (2, OVERLAY_R)] {
            let mut x = 2.0 * GAP;
            for k in 0..STRIP_FRAMES {
                put(mids[row], r, 1.0, k as f32 * STRIP_DT, &mut x);
            }
        }

        let mut x = 2.0 * GAP;
        for k in 0..EASE_FRAMES {
            let busy = k as f32 / (EASE_FRAMES - 1) as f32;
            put(mids[3], EASE_R, busy, k as f32 * EASE_DT, &mut x);
        }
    }
    // SAFETY: closes the BeginDraw above.
    unsafe { gfx.dc.EndDraw(None, None)? };
    gfx.save_png(&target, &path, None)?;
    println!("{path}");
    Ok(())
}
