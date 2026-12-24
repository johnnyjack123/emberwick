//! What the launcher found, merged into sections and ranked; the keyboard selection
//! over it. Pure data, so it can be tested without windows or sources.

use std::path::PathBuf;

use emberwick_core::tr;

use super::fuzzy::{Name, Query};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Apps,
    Files,
    Notes,
    /// One strip of thumbnails.
    Photos,
    /// "Ask the assistant", "Search the web": always last, without a heading.
    Actions,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Apps => tr!("Apps", "Apps"),
            Section::Files => tr!("Dateien", "Files"),
            Section::Notes => tr!("Notizen", "Notes"),
            Section::Photos => tr!("Fotos", "Photos"),
            Section::Actions => "",
        }
    }
}

/// What Enter does with a row.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A Start menu entry by its parsing name (`shell:AppsFolder\<id>`).
    App { id: String },
    File { path: PathBuf, dir: bool },
    Note { path: PathBuf, vault: Option<PathBuf> },
    Photo { path: PathBuf },
    Ask(String),
    Web(String),
    /// Opens the app's page where folders for the notes search are added.
    AddFolders,
    /// Asks the runtime to add the launcher's `--folder` to the notes search.
    AddFolder(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    App,
    Folder,
    File,
    Note,
    Photo,
    Assistant,
    Web,
    Add,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub section: Section,
    pub icon: Icon,
    pub title: String,
    /// Second line: where it is, or which part of a note.
    pub detail: String,
    /// Right-hand side, e.g. when a note was last indexed.
    pub meta: String,
    pub target: Target,
    pub score: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub section: Section,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug)]
pub struct AppEntry {
    pub name: String,
    pub id: String,
    pub matcher: Name,
}

impl AppEntry {
    pub fn new(name: String, id: String) -> AppEntry {
        AppEntry {
            matcher: Name::new(&name),
            name,
            id,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileHit {
    pub path: PathBuf,
    pub name: String,
    pub dir: bool,
    pub modified_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NoteHit {
    pub path: PathBuf,
    pub title: String,
    /// `Reisen › Norwegen`; may be empty.
    pub heading: String,
    pub snippet: String,
    /// Last complete sync of its folder, ms since 1970.
    pub synced_ms: i64,
    /// Found by meaning (else by words, while the model warms up).
    pub semantic: bool,
    /// The Obsidian vault it lies in, if any.
    pub vault: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhotoHit {
    pub path: PathBuf,
    pub title: String,
    /// When it was taken (`2024-08-12T14:03:00`); may be empty.
    pub taken: String,
    /// Its tags in the user's language, best first.
    pub tags: Vec<String>,
}

/// Everything besides the hits that shapes the list.
#[derive(Clone, Debug, Default)]
pub struct Extras {
    pub ask: bool,
    pub web: bool,
    /// No folder is approved for the notes search yet: offer to add one.
    pub add_folders_hint: bool,
    /// The launcher's `--folder` is not (or only partly) in the notes search: offer
    /// to add it.
    pub add_folder: Option<AddFolder>,
    /// Now, for "indexed 5 minutes ago".
    pub now_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AddFolder {
    pub path: PathBuf,
    /// Folders inside it are approved already.
    pub partly: bool,
}

impl AddFolder {
    fn row(&self, section: Section) -> Row {
        let name = self
            .path
            .file_name()
            .map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into_owned());
        Row {
            section,
            icon: Icon::Add,
            title: tr!("Ordner für die Suche hinzufügen", "Add this folder to the search").into(),
            detail: if self.partly {
                tr!(
                    "Bisher werden nur freigegebene Ordner darin nach Bedeutung durchsucht",
                    "So far only shared folders inside it are searched by meaning"
                )
                .into()
            } else {
                tr!(
                    "Notizen in „{name}“ nach Bedeutung finden; du wirst vorher gefragt",
                    "Find notes in \"{name}\" by meaning; you'll be asked first",
                    name = name
                )
            },
            meta: String::new(),
            target: Target::AddFolder(self.path.clone()),
            score: 0.0,
        }
    }
}

/// Rows per section, by how many sections have something: one section may fill
/// the window, three share it.
pub fn limit_for(sections: usize) -> usize {
    match sections {
        0 | 1 => 8,
        2 => 5,
        _ => 4,
    }
}

const MIN_APP_SCORE: f32 = 0.3;
/// Thumbnails in the photo strip.
pub const PHOTO_TILES: usize = 6;

pub fn merge(
    query: &str,
    apps: &[AppEntry],
    files: &[FileHit],
    notes: &[NoteHit],
    photos: &[PhotoHit],
    x: Extras,
) -> Vec<Group> {
    let text = query.trim();
    let q = Query::new(text);
    let mut groups = Vec::new();
    if !q.is_empty() {
        groups.push(Group {
            section: Section::Apps,
            rows: app_rows(&q, apps),
        });
        let note_rows = note_rows(&q, notes, x.now_ms);
        groups.push(Group {
            section: Section::Files,
            rows: file_rows(&q, files, notes),
        });
        groups.push(Group {
            section: Section::Notes,
            rows: note_rows,
        });
        groups.push(Group {
            section: Section::Photos,
            rows: photo_rows(photos),
        });
        groups.retain(|g| !g.rows.is_empty());
        let limit = limit_for(groups.len());
        for g in &mut groups {
            // The strip is one line, however many photos it holds.
            g.rows.truncate(if g.section == Section::Photos { PHOTO_TILES } else { limit });
        }
        // Stable: equal sections keep the order apps, files, notes.
        groups.sort_by(|a, b| best(b).total_cmp(&best(a)));
    }
    if x.add_folders_hint && q.is_empty() {
        groups.push(Group {
            section: Section::Notes,
            rows: vec![Row {
                section: Section::Notes,
                icon: Icon::Add,
                title: tr!(
                    "Notizen nach Bedeutung durchsuchen: Ordner hinzufügen",
                    "Search notes by meaning: add a folder"
                )
                .into(),
                detail: tr!(
                    "Öffnet die Einstellungen der Suche in der App",
                    "Opens the search settings in the app"
                )
                .into(),
                meta: String::new(),
                target: Target::AddFolders,
                score: 0.0,
            }],
        });
    }
    // Without a query it is the only row; with one it comes after the actions, so Enter
    // on a query never starts a question about folders.
    if let Some(a) = x.add_folder.as_ref().filter(|_| q.is_empty()) {
        groups.push(Group {
            section: Section::Notes,
            rows: vec![a.row(Section::Notes)],
        });
    }
    let mut actions = Vec::new();
    if !q.is_empty() && x.ask {
        actions.push(Row {
            section: Section::Actions,
            icon: Icon::Assistant,
            title: format!("{}: {text}", tr!("Assistent fragen", "Ask the assistant")),
            detail: String::new(),
            meta: String::new(),
            target: Target::Ask(text.into()),
            score: 0.0,
        });
    }
    if !q.is_empty() && x.web {
        actions.push(Row {
            section: Section::Actions,
            icon: Icon::Web,
            title: format!("{}: {text}", tr!("Im Web suchen", "Search the web")),
            detail: String::new(),
            meta: String::new(),
            target: Target::Web(text.into()),
            score: 0.0,
        });
    }
    if let Some(a) = x.add_folder.as_ref().filter(|_| !q.is_empty()) {
        actions.push(a.row(Section::Actions));
    }
    if !actions.is_empty() {
        groups.push(Group {
            section: Section::Actions,
            rows: actions,
        });
    }
    groups
}

fn best(g: &Group) -> f32 {
    g.rows.iter().map(|r| r.score).fold(0.0, f32::max)
}

fn app_rows(q: &Query, apps: &[AppEntry]) -> Vec<Row> {
    let mut scored: Vec<(f32, &AppEntry)> = apps
        .iter()
        .filter_map(|a| a.matcher.score(q).map(|s| (s, a)))
        .filter(|(s, _)| *s >= MIN_APP_SCORE)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    // The Start menu lists some programs twice (desktop and packaged); one is enough.
    let mut seen: Vec<&str> = Vec::new();
    scored.retain(|(_, a)| {
        let dup = seen.iter().any(|n| n.eq_ignore_ascii_case(&a.name));
        seen.push(&a.name);
        !dup
    });
    scored
        .into_iter()
        .map(|(s, a)| Row {
            section: Section::Apps,
            icon: Icon::App,
            title: a.name.clone(),
            detail: String::new(),
            meta: String::new(),
            target: Target::App { id: a.id.clone() },
            score: s,
        })
        .collect()
}

fn file_rows(q: &Query, files: &[FileHit], notes: &[NoteHit]) -> Vec<Row> {
    let mut rows: Vec<(i64, Row)> = files
        .iter()
        // A note found by the notes search shows there, with its heading.
        .filter(|f| !notes.iter().any(|n| same_path(&n.path, &f.path)))
        .map(|f| {
            // The index matched it by words; names that match well still lead.
            let s = Name::new(&f.name).score(q).unwrap_or(0.4).max(0.4) * 0.9;
            let parent = f.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
            (
                f.modified_ms,
                Row {
                    section: Section::Files,
                    icon: if f.dir { Icon::Folder } else { Icon::File },
                    title: f.name.clone(),
                    detail: parent,
                    meta: String::new(),
                    target: Target::File {
                        path: f.path.clone(),
                        dir: f.dir,
                    },
                    score: s,
                },
            )
        })
        .collect();
    rows.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then(b.0.cmp(&a.0)));
    rows.into_iter().map(|(_, r)| r).collect()
}

fn note_rows(q: &Query, notes: &[NoteHit], now_ms: i64) -> Vec<Row> {
    let mut rows: Vec<Row> = notes
        .iter()
        .enumerate()
        .map(|(rank, n)| {
            let by_title = Name::new(&n.title).score(q).unwrap_or(0.0) * 0.95;
            // The runtime ranks by meaning; its scores differ between models, the
            // order does not.
            let by_rank = (0.72 - 0.03 * rank as f32).max(0.35);
            let detail = match (n.heading.is_empty(), n.snippet.is_empty()) {
                (false, false) => format!("{} · {}", n.heading, n.snippet),
                (false, true) => n.heading.clone(),
                _ => n.snippet.clone(),
            };
            Row {
                section: Section::Notes,
                icon: Icon::Note,
                title: n.title.clone(),
                detail,
                meta: indexed_ago(n.synced_ms, now_ms),
                target: Target::Note {
                    path: n.path.clone(),
                    vault: n.vault.clone(),
                },
                score: by_title.max(by_rank),
            }
        })
        .collect();
    rows.sort_by(|a, b| b.score.total_cmp(&a.score));
    rows
}

fn photo_rows(photos: &[PhotoHit]) -> Vec<Row> {
    photos
        .iter()
        .enumerate()
        .map(|(rank, p)| {
            let mut detail = taken_date(&p.taken);
            let tags = p.tags.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            if !tags.is_empty() {
                if !detail.is_empty() {
                    detail.push_str(" · ");
                }
                detail.push_str(&tags);
            }
            Row {
                section: Section::Photos,
                icon: Icon::Photo,
                title: p.title.clone(),
                detail,
                meta: String::new(),
                target: Target::Photo { path: p.path.clone() },
                // Photos show what the words mean, never the words themselves: after an
                // app or note that matches, before files that only share a few letters.
                score: (0.55 - 0.02 * rank as f32).max(0.4),
            }
        })
        .collect()
}

/// `2024-08-12T14:03:00` as the user reads a date.
pub fn taken_date(iso: &str) -> String {
    let b = iso.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return String::new();
    }
    let (y, m, d) = (&iso[0..4], &iso[5..7], &iso[8..10]);
    match emberwick_core::i18n::lang() {
        emberwick_core::i18n::Lang::De => format!("{d}.{m}.{y}"),
        emberwick_core::i18n::Lang::En => format!("{y}-{m}-{d}"),
    }
}

fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// "indexed 5 min ago": how fresh the notes search is.
pub fn indexed_ago(synced_ms: i64, now_ms: i64) -> String {
    if synced_ms <= 0 {
        return tr!("noch nicht indexiert", "not indexed yet").into();
    }
    let min = ((now_ms - synced_ms).max(0) / 60_000) as u64;
    let (n, de, en) = match min {
        0 => return tr!("gerade indexiert", "indexed just now").into(),
        1..=59 => (min, "Min.", "min"),
        60..=2879 => (min / 60, "Std.", "h"),
        _ => (min / 1440, "Tg.", "d"),
    };
    match emberwick_core::i18n::lang() {
        emberwick_core::i18n::Lang::De => format!("indexiert vor {n} {de}"),
        emberwick_core::i18n::Lang::En => format!("indexed {n} {en} ago"),
    }
}

/// The selected row across all sections.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    pub index: usize,
    /// The user picked a row with the keyboard or mouse: keep it when results change.
    pub chosen: Option<Target>,
}

impl Selection {
    pub fn down(&mut self, rows: &[&Row]) {
        if self.index + 1 < rows.len() {
            self.index += 1;
        }
        self.chosen = rows.get(self.index).map(|r| r.target.clone());
    }

    pub fn up(&mut self, rows: &[&Row]) {
        self.index = self.index.saturating_sub(1);
        self.chosen = rows.get(self.index).map(|r| r.target.clone());
    }

    pub fn set(&mut self, index: usize, rows: &[&Row]) {
        if index < rows.len() {
            self.index = index;
            self.chosen = Some(rows[index].target.clone());
        }
    }

    /// After new results: the chosen row where it went, else the best one. A new
    /// query starts over.
    pub fn refresh(&mut self, rows: &[&Row], new_query: bool) {
        if new_query {
            self.chosen = None;
        }
        self.index = match &self.chosen {
            Some(t) => match rows.iter().position(|r| &r.target == t) {
                Some(i) => i,
                None => {
                    self.chosen = None;
                    0
                }
            },
            None => 0,
        };
        if rows.is_empty() {
            self.index = 0;
        }
    }
}

pub fn flat(groups: &[Group]) -> Vec<&Row> {
    groups.iter().flat_map(|g| g.rows.iter()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> Vec<AppEntry> {
        [
            ("Rechner", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            ("Microsoft Word", "word"),
            ("WordPad", "wordpad"),
            ("Editor", "notepad"),
            ("Visual Studio Code", "vscode"),
            ("Größenrechner", "groesse"),
            ("Microsoft Word", "word-desktop"),
        ]
        .into_iter()
        .map(|(n, id)| AppEntry::new(n.into(), id.into()))
        .collect()
    }

    fn file(path: &str) -> FileHit {
        let p = PathBuf::from(path);
        FileHit {
            name: p.file_name().unwrap().to_string_lossy().into(),
            path: p,
            dir: false,
            modified_ms: 0,
        }
    }

    fn note(path: &str, title: &str) -> NoteHit {
        NoteHit {
            path: path.into(),
            title: title.into(),
            heading: "Rezepte › Brot".into(),
            snippet: "Sauerteig über Nacht".into(),
            synced_ms: 1_000,
            semantic: true,
            vault: None,
        }
    }

    fn x() -> Extras {
        Extras {
            ask: true,
            web: true,
            add_folders_hint: false,
            add_folder: None,
            now_ms: 1_000 + 5 * 60_000,
        }
    }

    fn titles(groups: &[Group]) -> Vec<(Section, Vec<String>)> {
        groups
            .iter()
            .map(|g| (g.section, g.rows.iter().map(|r| r.title.clone()).collect()))
            .collect()
    }

    #[test]
    fn apps_rank_by_match_and_duplicates_go() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let g = merge("word", &apps(), &[], &[], &[], Extras::default());
        assert_eq!(
            titles(&g),
            [(Section::Apps, vec!["Microsoft Word".to_string(), "WordPad".into()])]
        );
        let g = merge("grosse", &apps(), &[], &[], &[], Extras::default());
        assert_eq!(g[0].rows[0].title, "Größenrechner");
        let g = merge("vsc", &apps(), &[], &[], &[], Extras::default());
        assert_eq!(g[0].rows[0].target, Target::App { id: "vscode".into() });
    }

    #[test]
    fn sections_follow_their_best_hit_and_share_the_space() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let files: Vec<FileHit> = (0..9).map(|i| file(&format!(r"C:\Daten\Brot {i}.txt"))).collect();
        let notes = vec![
            note(r"C:\Tresor\Sauerteig.md", "Sauerteig"),
            note(r"C:\Tresor\Brot.md", "Brot"),
            note(r"C:\Daten\Brot 3.txt", "Brot 3"),
        ];
        let g = merge("brot", &apps(), &files, &notes, &[], x());
        let order: Vec<Section> = g.iter().map(|g| g.section).collect();
        // The exact note title beats files that only start with the word; no app matches.
        assert_eq!(order, [Section::Notes, Section::Files, Section::Actions]);
        assert_eq!(g[0].rows[0].title, "Brot");
        // Two sections with hits: five rows each at most.
        assert_eq!(g[1].rows.len(), 5);
        // A file the notes search found shows once, as a note.
        assert!(g[1].rows.iter().all(|r| r.title != "Brot 3.txt"));
        assert_eq!(g[0].rows[0].meta, "indexiert vor 5 Min.");
        assert_eq!(g[0].rows[0].detail, "Rezepte › Brot · Sauerteig über Nacht");

        // An exact app wins over everything; three sections share eight rows.
        let notes = vec![note(r"C:\Tresor\Rechnen.md", "Rechnen lernen")];
        let files = vec![file(r"C:\Daten\Rechner.xlsx")];
        let g = merge("rechner", &apps(), &files, &notes, &[], x());
        let order: Vec<Section> = g.iter().map(|g| g.section).collect();
        assert_eq!(order, [Section::Apps, Section::Files, Section::Notes, Section::Actions]);
        assert_eq!(limit_for(3), 4);
    }

    #[test]
    fn actions_come_last_and_carry_the_query() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        let g = merge("  wie spät ist es  ", &[], &[], &[], &[], x());
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].section, Section::Actions);
        assert_eq!(g[0].rows[0].target, Target::Ask("wie spät ist es".into()));
        assert_eq!(g[0].rows[0].title, "Ask the assistant: wie spät ist es");
        assert_eq!(g[0].rows[1].target, Target::Web("wie spät ist es".into()));
        let off = Extras {
            ask: false,
            web: false,
            ..x()
        };
        assert!(merge("abc", &[], &[], &[], &[], off).is_empty());
        // An empty query shows nothing but the hint to add folders.
        assert!(merge("  ", &apps(), &[], &[], &[], x()).is_empty());
        let hint = Extras {
            add_folders_hint: true,
            ..x()
        };
        let g = merge("", &apps(), &[], &[], &[], hint.clone());
        assert_eq!(g[0].rows[0].target, Target::AddFolders);
        assert!(merge("word", &apps(), &[], &[], &[], hint).iter().all(|g| g.rows.iter().all(|r| r.target != Target::AddFolders)));
    }

    #[test]
    fn a_folder_outside_the_search_is_offered_last() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let folder = PathBuf::from(r"C:\Projekte\Steuer 2026");
        let add = Extras {
            add_folder: Some(AddFolder {
                path: folder.clone(),
                partly: false,
            }),
            ..x()
        };
        // Alone without a query, so Enter adds it.
        let g = merge("", &[], &[], &[], &[], add.clone());
        assert_eq!(titles(&g), [(Section::Notes, vec!["Ordner für die Suche hinzufügen".to_string()])]);
        assert_eq!(g[0].rows[0].target, Target::AddFolder(folder.clone()));
        assert_eq!(g[0].rows[0].detail, "Notizen in „Steuer 2026“ nach Bedeutung finden; du wirst vorher gefragt");
        // After the hits and the actions with one.
        let files = vec![file(r"C:\Projekte\Steuer 2026\Belege.pdf")];
        let g = merge("belege", &[], &files, &[], &[], add.clone());
        let rows = flat(&g);
        assert_eq!(rows[0].title, "Belege.pdf");
        assert_eq!(rows.last().unwrap().target, Target::AddFolder(folder.clone()));
        assert!(matches!(rows[1].target, Target::Ask(_)));
        let partly = Extras {
            add_folder: Some(AddFolder {
                path: PathBuf::from(r"D:\"),
                partly: true,
            }),
            ..x()
        };
        let g = merge("", &[], &[], &[], &[], partly);
        assert!(g[0].rows[0].detail.starts_with("Bisher werden nur freigegebene Ordner"));
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        let g = merge("", &[], &[], &[], &[], add);
        assert_eq!(g[0].rows[0].title, "Add this folder to the search");
    }

    #[test]
    fn notes_keep_the_runtime_order_unless_a_title_matches() {
        let notes = vec![
            note(r"C:\T\a.md", "Urlaubsplanung"),
            note(r"C:\T\b.md", "Packliste"),
            note(r"C:\T\c.md", "Norwegen"),
        ];
        let g = merge("norwegen", &[], &[], &notes, &[], Extras::default());
        let t: Vec<&str> = g[0].rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(t, ["Norwegen", "Urlaubsplanung", "Packliste"]);
    }

    #[test]
    fn photos_form_one_strip_after_strong_matches() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let photos: Vec<PhotoHit> = (0..9)
            .map(|i| PhotoHit {
                path: format!(r"C:\Bilder\IMG_{i}.jpg").into(),
                title: format!("IMG_{i}.jpg"),
                taken: if i == 0 { "2024-08-12T14:03:00".into() } else { String::new() },
                tags: vec!["Katze".into(), "Haustier".into(), "Tier".into(), "Sofa".into()],
            })
            .collect();
        let notes = vec![note(r"C:\T\Katze.md", "Katze")];
        let g = merge("katze", &apps(), &[], &notes, &photos, x());
        let order: Vec<Section> = g.iter().map(|g| g.section).collect();
        assert_eq!(order, [Section::Notes, Section::Photos, Section::Actions]);
        // Six tiles, though two sections otherwise share the space five rows each.
        assert_eq!(g[1].rows.len(), PHOTO_TILES);
        assert_eq!(g[1].rows[0].target, Target::Photo { path: r"C:\Bilder\IMG_0.jpg".into() });
        assert_eq!(g[1].rows[0].detail, "12.08.2024 · Katze, Haustier, Tier");
        assert_eq!(g[1].rows[1].detail, "Katze, Haustier, Tier");
        // Photos alone lead.
        let g = merge("katze", &[], &[], &[], &photos, x());
        assert_eq!(g[0].section, Section::Photos);
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert_eq!(taken_date("2024-08-12T14:03:00"), "2024-08-12");
        assert_eq!(taken_date(""), "");
    }

    #[test]
    fn indexed_ago_reads_naturally() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let h = 3_600_000;
        assert_eq!(indexed_ago(0, 5), "noch nicht indexiert");
        assert_eq!(indexed_ago(h, h + 30_000), "gerade indexiert");
        assert_eq!(indexed_ago(h, 3 * h), "indexiert vor 2 Std.");
        assert_eq!(indexed_ago(h, h + 72 * h), "indexiert vor 3 Tg.");
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert_eq!(indexed_ago(h, h + 7 * 60_000), "indexed 7 min ago");
    }

    #[test]
    fn the_selection_moves_and_stays_on_the_chosen_row() {
        let a = merge("e", &apps(), &[], &[], &[], x());
        let rows = flat(&a);
        let mut sel = Selection::default();
        sel.up(&rows);
        assert_eq!(sel.index, 0);
        for _ in 0..50 {
            sel.down(&rows);
        }
        assert_eq!(sel.index, rows.len() - 1, "stops at the end");
        sel.set(1, &rows);
        let chosen = rows[1].target.clone();
        // More results arrive: the chosen row stays selected where it moved to.
        let mut more: Vec<Row> = rows.iter().map(|r| (*r).clone()).collect();
        more.insert(0, more[3].clone());
        let more_refs: Vec<&Row> = more.iter().collect();
        sel.refresh(&more_refs, false);
        assert_eq!(more_refs[sel.index].target, chosen);
        // Gone: back to the best row. A new query starts at the top.
        sel.refresh(&more_refs[..1], false);
        assert_eq!((sel.index, sel.chosen.is_none()), (0, true));
        sel.set(2, &more_refs);
        sel.refresh(&more_refs, true);
        assert_eq!(sel.index, 0);
        sel.refresh(&[], false);
        assert_eq!(sel.index, 0);
    }
}
