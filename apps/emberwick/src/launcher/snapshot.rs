//! `--snapshot <dir>`: renders the launcher's states offscreen, dark and light,
//! over the pill's synthetic desktop. Demo data only: never the user's apps,
//! files or notes.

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
use super::results::{AppEntry, FileHit, NoteHit};
use super::view::{Launcher, Meaning, SEARCH_H, Setup, Sources, WIDTH};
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
    let states: [(&str, Prepare); 5] = [
        ("empty", empty),
        ("all", all),
        ("notes-obsidian", notes_obsidian),
        ("loading", loading),
        ("error", error),
    ];
    for mode in [Mode::Dark, Mode::Light] {
        let theme = Theme::new(mode, AccentPalette::DEFAULT);
        let desk = desktop(&gfx, mode)?;
        for (name, prepare) in states {
            let mut l = launcher(&gfx);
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

fn launcher(gfx: &Gfx) -> Launcher<'static> {
    let mut l = Launcher::new(Setup {
        ipc: None,
        settings: Settings::default(),
        folder: None,
        sources: Sources {
            apps: None,
            files: None,
            notes: None,
        },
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
