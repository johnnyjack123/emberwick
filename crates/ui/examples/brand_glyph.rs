//! The brand glyph (`pilotlight_ui::brand::Flame`) rendered offscreen, at the sizes the
//! overlay (r = 8 DIP) and the pill (r = 9 DIP) use, on light and dark acrylic.
//!
//! ```text
//! cargo run -p pilotlight-ui --release --example brand_glyph                  writes out/brand_glyph.png
//! cargo run -p pilotlight-ui --release --example brand_glyph -- out/x.png
//! ```
//!
//! One band per theme, left to right: overlay and pill size at 100, 125, 150, 175 and
//! 200 %; one large flame; the pill size at 175 % while flickering, t = 0, 0.1 … 0.7 s;
//! the still pill size at 175 %, enlarged 4x without smoothing.

use pilotlight_ui::brand::Flame;
use pilotlight_ui::gfx::{Gfx, rect, v2};
use pilotlight_ui::theme::{AccentPalette, Color, Mode, Theme};
use windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::core::Result;

const SCALES: [f32; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];
const OVERLAY_R: f32 = 8.0;
const PILL_R: f32 = 9.0;
const TARGET_SCALE: f32 = 1.75;
const LARGE_R: f32 = 48.0;
const FLICKER_FRAMES: usize = 8;
const ZOOM: f32 = 4.0;
const W: f32 = 1080.0;
const BAND: f32 = 160.0;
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
    if let Some(dir) = std::path::Path::new(&path).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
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

    let target = gfx.create_target_bitmap(W as u32, (BAND * modes.len() as f32) as u32, 96.0)?;
    // SAFETY: drawing into our own target between BeginDraw and EndDraw.
    unsafe {
        gfx.dc.SetTarget(&target);
        gfx.dc.SetDpi(96.0, 96.0);
        gfx.dc.BeginDraw();
    }
    for (i, (&bg, tile)) in backgrounds.iter().zip(&tiles).enumerate() {
        let top = i as f32 * BAND;
        let mid = top + BAND / 2.0;
        gfx.fill_rect(rect(0.0, top, W, top + BAND), bg);
        let mut x = 2.0 * GAP;
        let put = |r: f32, flicker: f32, t: f32, x: &mut f32| {
            flame.draw(&gfx, v2(*x + r, mid), r, 1.0, flicker, t);
            *x += 2.0 * r + GAP;
        };
        for s in SCALES {
            put(OVERLAY_R * s, 0.0, 0.0, &mut x);
            put(PILL_R * s, 0.0, 0.0, &mut x);
        }
        x += GAP;
        put(LARGE_R, 0.0, 0.0, &mut x);
        x += GAP;
        for k in 0..FLICKER_FRAMES {
            put(PILL_R * TARGET_SCALE, 1.0, k as f32 * 0.1, &mut x);
        }
        x += GAP;
        // SAFETY: `tile` is a finished bitmap, not the current target.
        unsafe {
            let size = tile.GetPixelSize();
            let (w, h) = (size.width as f32 * ZOOM, size.height as f32 * ZOOM);
            gfx.dc.DrawBitmap(
                tile,
                Some(&rect(x, mid - h / 2.0, x + w, mid + h / 2.0)),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
                None,
            );
        }
    }
    // SAFETY: closes the BeginDraw above.
    unsafe { gfx.dc.EndDraw(None, None)? };
    gfx.save_png(&target, &path, None)?;
    println!("{path}");
    Ok(())
}
