//! Renders the Emberwick icon from the SVG sources in `packaging/icon/`:
//!
//! - `out/emberwick.ico` and the package logos from `emberwick.svg`, and from
//!   `emberwick.small.svg` for the frames up to 32 px,
//! - `out/preview.png`: the icon at every size on the light and dark taskbar and
//!   acrylic of Windows 11,
//! - `variants/preview.png`: such a sheet (taskbars only) for the chosen icon and every
//!   drawing in `variants/`, and `variants/gallery.png` with all of them side by side.
//!
//! ```text
//! cargo run --release --manifest-path packaging/icon/render/Cargo.toml
//! cargo run --release --manifest-path packaging/icon/render/Cargo.toml -- --sheet <dir> <png>
//! cargo run --release --manifest-path packaging/icon/render/Cargo.toml -- --gallery <dir> <png> <px>
//! ```
//!
//! `--sheet` draws only the size sheet of the drawings in `<dir>`, `--gallery` all of
//! them side by side at one size; both are for trying out drafts without touching `out/`.

use std::error::Error;
use std::path::{Path, PathBuf};

use resvg::tiny_skia::{FilterQuality, Paint, Pixmap, PixmapPaint, Rect, Transform};
use resvg::usvg;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Frames of the .ico. 28 px is the small icon (tray) at 175 %, the scale of the
/// target device; without it Windows shrinks the 32 px frame and blurs it.
const ICO_SIZES: [u32; 9] = [16, 20, 24, 28, 32, 40, 48, 64, 256];
/// Sizes up to this use the small drawing (`<name>.small.svg`) if there is one: a
/// line that looks right at 64 px thins out to a hairline at 16.
const SMALL_MAX: u32 = 32;
/// Package logos as in `packaging/Assets/`: file, pixels, share of the canvas the
/// drawing fills (tiles get more padding, the shell shows them larger), and whether
/// the small drawing is used. Without a resources.pri the shell has no
/// `targetsize-*` variants and shrinks the 44 px logo itself, down to 24 px on the
/// taskbar, so that logo needs the strokes of the small drawing.
const LOGOS: [(&str, u32, f32, bool); 3] = [
    ("Square44x44Logo.png", 44, 0.9, true),
    ("Square150x150Logo.png", 150, 0.62, false),
    ("StoreLogo.png", 50, 0.9, true),
];
/// Taskbar of Windows 11, light and dark, then acrylic (flyouts, Start), light and dark.
const BACKGROUNDS: [u32; 4] = [0xF3F3F3, 0x202020, 0xF9F9F9, 0x2C2C2C];
/// The variants sheet shows only the taskbars: acrylic looks nearly the same, and the
/// sheet would grow twice as large.
const TASKBARS: &[u32] = &[0xF3F3F3, 0x202020];
/// Size of the drawings in the gallery: large enough to judge the drawing itself.
const GALLERY_SIZE: u32 = 96;
const PREVIEW_SIZES: [u32; 7] = [16, 20, 24, 28, 32, 48, 64];
/// Small sizes again, enlarged without smoothing so single pixels can be judged.
const PREVIEW_ZOOM: [(u32, u32); 3] = [(16, 6), (24, 4), (32, 3)];
const GAP: u32 = 16;

fn parse(path: &Path) -> Result<usvg::Tree> {
    // fsguard: allow(maintainer tool in its own workspace, not shipped: reads the SVG sources and writes packaging/icon/out or the paths given to it)
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(usvg::Tree::from_data(&data, &usvg::Options::default())
        .map_err(|e| format!("{}: {e}", path.display()))?)
}

fn is_small_drawing(path: &Path) -> bool {
    path.to_string_lossy().ends_with(".small.svg")
}

struct Icon {
    large: usvg::Tree,
    small: Option<usvg::Tree>,
}

impl Icon {
    /// The drawing at `path` and its small companion `<name>.small.svg`, if any.
    fn load(path: &Path) -> Result<Icon> {
        let small = path.with_extension("small.svg");
        Ok(Icon {
            large: parse(path)?,
            // fsguard: allow(maintainer tool in its own workspace, not shipped: reads the SVG sources and writes packaging/icon/out or the paths given to it)
            small: small.exists().then(|| parse(&small)).transpose()?,
        })
    }

    /// The drawing Windows should get at `size` pixels.
    fn render(&self, size: u32, fill: f32) -> Result<Pixmap> {
        let small = size <= SMALL_MAX;
        self.render_with(size, fill, small)
    }

    /// `fill` is the share of the canvas the drawing occupies, centred.
    fn render_with(&self, size: u32, fill: f32, small: bool) -> Result<Pixmap> {
        let tree = match &self.small {
            Some(s) if small => s,
            _ => &self.large,
        };
        let mut pm = Pixmap::new(size, size).ok_or("empty pixmap")?;
        let (w, h) = (tree.size().width(), tree.size().height());
        let k = size as f32 * fill / w.max(h);
        let t = Transform::from_row(
            k,
            0.0,
            0.0,
            k,
            (size as f32 - w * k) / 2.0,
            (size as f32 - h * k) / 2.0,
        );
        resvg::render(tree, t, &mut pm.as_mut());
        Ok(pm)
    }
}

/// 32-bit frame as .ico files store it: BITMAPINFOHEADER with doubled height
/// (colour and mask bitmaps), bottom-up BGRA rows with straight alpha, then an
/// all-zero AND mask, since transparency comes from alpha.
fn dib(pm: &Pixmap) -> Vec<u8> {
    let s = pm.width();
    let mask_stride = s.div_ceil(32) * 4;
    let image_size = s * s * 4 + mask_stride * s;
    let mut out = Vec::with_capacity(40 + image_size as usize);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(s as i32).to_le_bytes());
    out.extend_from_slice(&(2 * s as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&image_size.to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for row in pm.pixels().chunks(s as usize).rev() {
        for p in row {
            let c = p.demultiply();
            out.extend_from_slice(&[c.blue(), c.green(), c.red(), c.alpha()]);
        }
    }
    out.resize(out.len() + (mask_stride * s) as usize, 0);
    out
}

/// DIB frames below 256 px (every icon API reads them), PNG for 256 px as the
/// shell expects.
fn write_ico(icon: &Icon, path: &Path) -> Result<()> {
    let frames = ICO_SIZES
        .iter()
        .map(|&s| {
            let pm = icon.render(s, 1.0)?;
            Ok(if s >= 256 { pm.encode_png()? } else { dib(&pm) })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(frames.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * frames.len();
    for (&s, f) in ICO_SIZES.iter().zip(&frames) {
        let dim = if s >= 256 { 0 } else { s as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(f.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += f.len();
    }
    for f in &frames {
        out.extend_from_slice(f);
    }
    // fsguard: allow(maintainer tool in its own workspace, not shipped: reads the SVG sources and writes packaging/icon/out or the paths given to it)
    std::fs::write(path, out)?;
    Ok(())
}

fn paint(rgb: u32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255);
    p
}

/// One row per background and icon: every size in `sizes`, then the zoomed ones.
fn write_preview(icons: &[Icon], sizes: &[u32], backgrounds: &[u32], path: &Path) -> Result<()> {
    let zoomed = PREVIEW_ZOOM.iter().map(|(s, z)| s * z);
    let row_h = sizes.iter().copied().chain(zoomed).max().unwrap_or(0) + GAP;
    let width = GAP
        + sizes.iter().map(|s| s + GAP).sum::<u32>()
        + PREVIEW_ZOOM.iter().map(|(s, z)| s * z + GAP).sum::<u32>();
    let rows = icons.len() as u32 * backgrounds.len() as u32;
    let mut sheet = Pixmap::new(width, row_h * rows).ok_or("empty sheet")?;
    let rows = icons
        .iter()
        .flat_map(|icon| backgrounds.iter().map(move |&bg| (icon, bg)));
    for (i, (icon, bg)) in rows.enumerate() {
        let top = i as u32 * row_h;
        let band = Rect::from_xywh(0.0, top as f32, width as f32, row_h as f32).ok_or("band")?;
        sheet.fill_rect(band, &paint(bg), Transform::identity(), None);
        let mid = (top + row_h / 2) as i32;
        let mut x = GAP;
        for &s in sizes {
            let pm = icon.render(s, 1.0)?;
            let y = mid - (s / 2) as i32;
            sheet.draw_pixmap(
                x as i32,
                y,
                pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            x += s + GAP;
        }
        for (s, z) in PREVIEW_ZOOM {
            // Composite first, so the zoom shows the pixels the taskbar would show.
            let mut tile = Pixmap::new(s, s).ok_or("empty tile")?;
            let all = Rect::from_xywh(0.0, 0.0, s as f32, s as f32).ok_or("tile")?;
            tile.fill_rect(all, &paint(bg), Transform::identity(), None);
            let pm = icon.render(s, 1.0)?;
            tile.draw_pixmap(
                0,
                0,
                pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            let zoom = PixmapPaint {
                quality: FilterQuality::Nearest,
                ..PixmapPaint::default()
            };
            let y = mid - (s * z / 2) as i32;
            let t = Transform::from_row(z as f32, 0.0, 0.0, z as f32, x as f32, y as f32);
            sheet.draw_pixmap(0, 0, tile.as_ref(), &zoom, t, None);
            x += s * z + GAP;
        }
    }
    sheet.save_png(path)?;
    Ok(())
}

/// Every icon side by side at one size, one row per background: compares the
/// drawings themselves, where the sheet compares sizes.
fn write_gallery(icons: &[Icon], size: u32, path: &Path) -> Result<()> {
    let cell = size + 2 * GAP;
    let mut sheet = Pixmap::new(
        cell * icons.len().max(1) as u32,
        cell * BACKGROUNDS.len() as u32,
    )
    .ok_or("empty gallery")?;
    for (row, &bg) in BACKGROUNDS.iter().enumerate() {
        let top = row as u32 * cell;
        let band =
            Rect::from_xywh(0.0, top as f32, sheet.width() as f32, cell as f32).ok_or("band")?;
        sheet.fill_rect(band, &paint(bg), Transform::identity(), None);
        for (col, icon) in icons.iter().enumerate() {
            let pm = icon.render(size, 1.0)?;
            sheet.draw_pixmap(
                (col as u32 * cell + GAP) as i32,
                (top + GAP) as i32,
                pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }
    sheet.save_png(path)?;
    Ok(())
}

/// The drawings in `dir` (each with its small companion), sorted by name.
fn variants(dir: &Path) -> Result<Vec<Icon>> {
    // fsguard: allow(maintainer tool in its own workspace, not shipped: reads the SVG sources and writes packaging/icon/out or the paths given to it)
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "svg") && !is_small_drawing(p))
        .collect();
    paths.sort();
    paths.iter().map(|p| Icon::load(p)).collect()
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag, dir, png] if flag == "--sheet" => {
            write_preview(
                &variants(Path::new(dir))?,
                &PREVIEW_SIZES,
                &BACKGROUNDS,
                Path::new(png),
            )?;
            println!("{png}");
            return Ok(());
        }
        [flag, dir, png, size] if flag == "--gallery" => {
            write_gallery(&variants(Path::new(dir))?, size.parse()?, Path::new(png))?;
            println!("{png}");
            return Ok(());
        }
        [] => {}
        _ => return Err("usage: [--sheet <dir> <png> | --gallery <dir> <png> <px>]".into()),
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("render/ has no parent")?;
    let master = root.join("emberwick.svg");
    let out = root.join("out");
    // fsguard: allow(maintainer tool in its own workspace, not shipped: reads the SVG sources and writes packaging/icon/out or the paths given to it)
    std::fs::create_dir_all(&out)?;
    let icon = Icon::load(&master)?;
    write_ico(&icon, &out.join("emberwick.ico"))?;
    for (name, size, fill, small) in LOGOS {
        icon.render_with(size, fill, small)?
            .save_png(out.join(name))?;
    }
    let mut sizes = PREVIEW_SIZES.to_vec();
    sizes.push(256);
    write_preview(
        std::slice::from_ref(&icon),
        &sizes,
        &BACKGROUNDS,
        &out.join("preview.png"),
    )?;
    println!("{}", out.display());

    // The chosen icon first, so the sheets compare it with the other drawings.
    let dir = root.join("variants");
    let mut icons = vec![Icon::load(&master)?];
    icons.extend(variants(&dir)?);
    write_preview(&icons, &PREVIEW_SIZES, TASKBARS, &dir.join("preview.png"))?;
    write_gallery(&icons, GALLERY_SIZE, &dir.join("gallery.png"))?;
    println!("{}", dir.display());
    Ok(())
}
