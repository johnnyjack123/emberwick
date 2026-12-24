//! `--snapshot <dir>`: renders the launcher's states offscreen, dark and light,
//! over the pill's synthetic desktop. Demo data only: never the user's apps,
//! files, notes or photos (the thumbnails are drawn here).

use std::path::{Path, PathBuf};

use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_NORMAL;
use windows::core::Result;

use emberwick_core::config::Launcher as Settings;
use emberwick_core::i18n::Text;
use emberwick_ui::gfx::Gfx;
use emberwick_ui::host::render_offscreen;
use emberwick_ui::text;
use emberwick_ui::theme::{AccentPalette, Mode, Theme};

use super::notes::Folder;
use super::photos::Thumb;
use super::results::{AppEntry, FileHit, NoteHit, PhotoHit};
use super::view::{Launcher, Meaning, SEARCH_H, Setup, Sources, Thumbnail, WIDTH};
use crate::assist::snapshot::{DESK, DPI, Place, compose, desktop};

const MAX_H: f32 = 600.0;
const TOP: f32 = 140.0;

type Prepare = fn(&mut Launcher);

fn now_ms() -> i64 {
    emberwick_core::time::now_ms()
}

fn t(de: &'static str, en: &'static str) -> String {
    Text::new(de, en).get().to_string()
}

pub fn render_all(dir: &Path) -> Result<()> {
    let _out = emberwick_core::files::grant_output_dir(dir).map_err(|e| {
        windows::core::Error::new(windows::core::HRESULT(0x8007_0003u32 as i32), e.to_string())
    })?;
    let gfx = Gfx::new()?;
    let states: [(&str, Prepare); 10] = [
        ("empty", empty),
        ("all", all),
        ("photos", photos),
        ("notes-obsidian", notes_obsidian),
        ("loading", loading),
        ("error", error),
        ("folder-add", folder_add),
        ("folder-search", folder_search),
        ("folder-asking", folder_asking),
        ("folder-added", folder_added),
    ];
    for mode in [Mode::Dark, Mode::Light] {
        let theme = Theme::new(mode, AccentPalette::DEFAULT);
        let desk = desktop(&gfx, mode)?;
        for (name, prepare) in states {
            let folder = name.starts_with("folder-").then(|| PathBuf::from(FOLDER));
            let mut l = launcher(&gfx, folder);
            prepare(&mut l);
            let off = render_offscreen(&gfx, &mut l, &theme, (WIDTH, MAX_H), DPI, 0.5, 60.0)?;
            let suffix = if mode == Mode::Dark { "dark" } else { "light" };
            let path = dir.join(format!("launcher-{name}-{suffix}.png"));
            compose(&gfx, &theme, &desk, &off.bitmap, off.client, None, &path, Place::Top(TOP))?;
        }
    }
    let _ = DESK;
    Ok(())
}

/// The folder of the Explorer menu's states: not in the notes search.
const FOLDER: &str = r"C:\Users\Demo\Documents\Steuererklärung 2026";

fn launcher(gfx: &Gfx, folder: Option<PathBuf>) -> Launcher<'static> {
    let mut l = Launcher::new(Setup {
        ipc: None,
        settings: Settings::default(),
        folder,
        sources: Sources {
            apps: None,
            files: None,
            notes: None,
            photos: None,
        },
        wake: None,
        max_h: MAX_H,
        width: WIDTH,
        query: None,
        font: text::format(gfx, text::FONT_TEXT, 20.0, DWRITE_FONT_WEIGHT_NORMAL).ok(),
    });
    l.demo = true;
    l.apps = Some(
        [
            ("Rechner", "calc"),
            ("Microsoft Edge", "edge"),
            ("Editor", "notepad"),
            ("Outlook", "outlook"),
            ("Brotzeit-Planer", "planer"),
        ]
        .into_iter()
        .map(|(n, id)| AppEntry::new(n.into(), id.into()))
        .collect(),
    );
    l.folders = Some(Ok(vec![Folder {
        path: PathBuf::from(r"C:\Users\Demo\Notizen"),
        state: "ready".into(),
        files: 1834,
        synced_ms: now_ms() - 12 * 60_000,
    }]));
    l.meaning = Meaning::Warm;
    let _ = SEARCH_H;
    l
}

fn type_query(l: &mut Launcher, q: &str) {
    l.field.set_text(q);
    l.set_query_for_demo(q);
}

fn note(path: &str, title: &str, heading: &str, snippet: &str, vault: bool) -> NoteHit {
    NoteHit {
        path: PathBuf::from(path),
        title: title.into(),
        heading: heading.into(),
        snippet: snippet.into(),
        synced_ms: now_ms() - 12 * 60_000,
        semantic: true,
        vault: vault.then(|| PathBuf::from(r"C:\Users\Demo\Notizen")),
    }
}

fn file(path: &str, dir: bool) -> FileHit {
    let p = PathBuf::from(path);
    FileHit {
        name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        path: p,
        dir,
        modified_ms: 0,
    }
}

/// Just opened, no folder for the notes yet: the hint to add one.
fn empty(l: &mut Launcher) {
    l.folders = Some(Ok(Vec::new()));
    l.rebuild(true);
}

/// Apps, files and notes for one query, with the actions below.
fn all(l: &mut Launcher) {
    type_query(l, "br");
    l.files = vec![
        file(r"C:\Users\Demo\Documents\Brief an die Vermieterin.docx", false),
        file(r"C:\Users\Demo\Pictures\Brotkorb.jpg", false),
        file(r"C:\Users\Demo\Documents\Briefe", true),
    ];
    l.notes_meaning = (
        l.generation(),
        vec![
            note(
                r"C:\Users\Demo\Notizen\Rezepte\Brot.md",
                &t("Brot", "Bread"),
                &t("Rezepte › Sauerteig", "Recipes › Sourdough"),
                &t(
                    "Über Nacht gehen lassen, dann bei 250 Grad backen.",
                    "Let it rise overnight, then bake at 250 degrees.",
                ),
                true,
            ),
            note(
                r"C:\Users\Demo\Notizen\Einkauf.md",
                &t("Wocheneinkauf", "Weekly shopping"),
                "",
                &t("Mehl, Hefe, Butter, Brötchen für Sonntag", "Flour, yeast, butter, rolls for Sunday"),
                true,
            ),
        ],
    );
    l.rebuild(false);
}

/// Only notes match; the selected one lies in a vault.
fn notes_obsidian(l: &mut Launcher) {
    type_query(l, &t("wie backe ich brot", "how do I bake bread"));
    l.notes_meaning = (
        l.generation(),
        vec![
            note(
                r"C:\Users\Demo\Notizen\Rezepte\Brot.md",
                &t("Brot", "Bread"),
                &t("Rezepte › Sauerteig", "Recipes › Sourdough"),
                &t(
                    "Über Nacht gehen lassen, dann bei 250 Grad backen.",
                    "Let it rise overnight, then bake at 250 degrees.",
                ),
                true,
            ),
            note(
                r"C:\Users\Demo\Notizen\Backen\Ofen.md",
                &t("Ofen einstellen", "Oven settings"),
                &t("Temperaturen", "Temperatures"),
                &t("Ober- und Unterhitze für Brot, Umluft für Kekse.", "Top and bottom heat for bread, fan for cookies."),
                true,
            ),
        ],
    );
    l.rebuild(false);
}

/// The model is still loading: words only, and the status line says so.
fn loading(l: &mut Launcher) {
    l.meaning = Meaning::Loading;
    type_query(l, "urlaub");
    l.notes_words = (
        l.generation(),
        vec![note(
            r"C:\Users\Demo\Notizen\Reisen\Norwegen.md",
            &t("Urlaub in Norwegen", "Holiday in Norway"),
            &t("Packliste", "Packing list"),
            &t("Regenjacke, Wanderschuhe, Fähre ab Kiel buchen", "Rain jacket, hiking boots, book the ferry from Kiel"),
            false,
        )],
    );
    l.rebuild(false);
}

/// Opening failed, and Windows Search is off.
fn error(l: &mut Launcher) {
    l.files_off = Some("0x80070422".into());
    type_query(l, "rechner");
    l.rebuild(false);
    l.set_error_for_demo(&t(
        "Öffnen fehlgeschlagen: Zugriff verweigert",
        "Couldn't open it: access denied",
    ));
}

/// Photos by what they show, under a note; one thumbnail still on its way.
fn photos(l: &mut Launcher) {
    type_query(l, &t("berge am see", "mountains by a lake"));
    l.notes_meaning = (
        l.generation(),
        vec![note(
            r"C:\Users\Demo\Notizen\Reisen\Dolomiten.md",
            &t("Dolomiten", "Dolomites"),
            &t("Wanderungen", "Hikes"),
            &t("Pragser Wildsee früh morgens, dann zur Seekofelhütte", "Lake Braies early in the morning, then up to the hut"),
            true,
        )],
    );
    let hits: Vec<PhotoHit> = (0..6)
        .map(|i| {
            let name = format!("IMG_{:04}.jpg", 2041 + i * 7);
            PhotoHit {
                path: PathBuf::from(format!(r"C:\Users\Demo\Bilder\Urlaub 2024\{name}")),
                title: name,
                taken: format!("2024-08-{:02}T09:{:02}:00", 12 + i / 2, 10 + i * 3),
                tags: vec![t("Berg", "mountain"), t("See", "lake"), t("Himmel", "sky")],
            }
        })
        .collect();
    for (i, h) in hits.iter().enumerate() {
        let slot = if i == 5 {
            Thumbnail::Waiting
        } else {
            Thumbnail::Pixels(demo_thumb(&h.path, i))
        };
        l.thumbs.insert(h.path.clone(), slot);
    }
    l.photos = (l.generation(), hits);
    l.rebuild(false);
    // The second photo, to show the selection and its caption.
    l.select_photo_for_demo(1);
}

/// A drawn landscape: sky, mountains, a lake. Each `seed` changes light and peaks.
fn demo_thumb(path: &std::path::Path, seed: usize) -> Thumb {
    let (w, h) = (192usize, 144usize);
    // Sky top and horizon, mountain, water: morning, noon, dusk, overcast, evening.
    let palettes: [[[f32; 3]; 4]; 5] = [
        [[0.36, 0.56, 0.86], [0.86, 0.90, 0.96], [0.33, 0.38, 0.47], [0.20, 0.42, 0.52]],
        [[0.20, 0.45, 0.85], [0.70, 0.84, 0.96], [0.28, 0.36, 0.30], [0.12, 0.38, 0.45]],
        [[0.30, 0.25, 0.50], [0.98, 0.62, 0.40], [0.25, 0.20, 0.30], [0.35, 0.25, 0.35]],
        [[0.62, 0.66, 0.72], [0.86, 0.88, 0.90], [0.40, 0.43, 0.46], [0.36, 0.44, 0.48]],
        [[0.12, 0.20, 0.42], [0.95, 0.72, 0.45], [0.18, 0.18, 0.26], [0.20, 0.24, 0.36]],
    ];
    let [sky_top, sky_low, rock, water] = palettes[seed % palettes.len()];
    let peaks: Vec<(f32, f32, f32)> = (0..3)
        .map(|k| {
            let r = ((seed * 7 + k * 13) % 17) as f32 / 17.0;
            (0.15 + 0.35 * k as f32 + 0.1 * r, 0.22 + 0.2 * r, 1.1 + 0.8 * r)
        })
        .collect();
    let horizon = 0.66;
    let sun = (0.25 + 0.5 * ((seed * 5) % 7) as f32 / 7.0, 0.22);
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0));
    let ridge = |x: f32| {
        peaks
            .iter()
            .map(|&(c, top, slope)| top + (x - c).abs() * slope)
            .fold(horizon, f32::min)
    };
    let mut bgra = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            // The lake mirrors what lies above the horizon, darker.
            let (sy, reflected) = if fy > horizon { (2.0 * horizon - fy, true) } else { (fy, false) };
            let r = ridge(fx);
            let mut c = if sy >= r {
                let snow = sy < r + 0.05 && r < 0.4;
                if snow { [0.93, 0.94, 0.96] } else { mix(rock, [0.1, 0.1, 0.12], (sy - r) * 1.5) }
            } else {
                let mut c = mix(sky_top, sky_low, sy / horizon);
                let d = ((fx - sun.0).powi(2) * 1.8 + (sy - sun.1).powi(2)).sqrt();
                if d < 0.06 {
                    c = mix(c, [1.0, 0.96, 0.85], 1.0);
                } else if d < 0.2 {
                    c = mix(c, [1.0, 0.92, 0.75], (0.2 - d) * 2.0);
                }
                c
            };
            if reflected {
                let ripple = ((y as f32 * 0.9).sin() * 0.5 + 0.5) * 0.08;
                c = mix(mix(c, water, 0.55), [0.0, 0.0, 0.0], 0.1 + ripple);
            }
            let o = (y * w + x) * 4;
            bgra[o] = (c[2] * 255.0) as u8;
            bgra[o + 1] = (c[1] * 255.0) as u8;
            bgra[o + 2] = (c[0] * 255.0) as u8;
            bgra[o + 3] = 255;
        }
    }
    Thumb {
        path: path.to_path_buf(),
        width: w as u32,
        height: h as u32,
        bgra,
    }
}

/// Opened from Explorer on a folder outside the notes search: the offer to add it.
fn folder_add(l: &mut Launcher) {
    l.rebuild(true);
}

/// Files in the folder, the offer to add it after the actions.
fn folder_search(l: &mut Launcher) {
    type_query(l, &t("beleg", "receipt"));
    l.files = vec![
        file(&format!(r"{FOLDER}\{}", t("Belege Handwerker.pdf", "Receipts tradesmen.pdf")), false),
        file(&format!(r"{FOLDER}\{}", t("Belege", "Receipts")), true),
    ];
    l.rebuild(false);
}

/// The runtime asks whether the folder may be searched.
fn folder_asking(l: &mut Launcher) {
    l.set_adding_for_demo();
}

/// The user agreed: the folder is being indexed, and the status line says so.
fn folder_added(l: &mut Launcher) {
    if let Some(Ok(f)) = &mut l.folders {
        f.push(Folder {
            path: PathBuf::from(FOLDER),
            state: "syncing".into(),
            files: 0,
            synced_ms: 0,
        });
    }
    l.rebuild(true);
    l.set_notice_for_demo(
        &t(
            "Ordner hinzugefügt, er wird jetzt indexiert.",
            "Folder added, it's being indexed now.",
        ),
        false,
    );
}
