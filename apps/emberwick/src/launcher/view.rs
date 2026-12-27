//! The launcher window: a search box, the results in sections below it, and a
//! status line. Grows downwards from a fixed top edge as results arrive.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, ID2D1Bitmap1,
};
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat, IDWriteTextLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::Result;

use emberwick_core::config::Launcher as Settings;
use emberwick_core::ipc::Command;
use emberwick_core::{app, info, tr, warn};
use emberwick_ui::gfx::{Gfx, Rect, RectExt, inflate, rect, v2};
use emberwick_ui::host::{Presence, Scene};
use emberwick_ui::text::{self, icon};
use emberwick_ui::theme::{Color, Theme};
use emberwick_ui::widget::{Action, Cx, DrawCx, Input, Router, Widget};
use emberwick_ui::widgets::{TextField, TextFieldStyle};

use super::notes::{self, Coverage, Event as NotesEvent, Folder, Notes};
use super::open::{self, How};
use super::photos::{Event as PhotosEvent, Photos, Thumb};
use super::results::{
    self, AddFolder, AppEntry, Extras, FileHit, Group, Icon, NoteHit, PhotoHit, Row, Section, Selection,
    Target,
};
use crate::worker::Ipc;

pub const WIDTH: f32 = 680.0;
pub const SEARCH_H: f32 = 60.0;
const HEADER_H: f32 = 28.0;
const ROW_H: f32 = 38.0;
const ROW_DETAIL_H: f32 = 50.0;
const FOOTER_H: f32 = 30.0;
const LIST_PAD: f32 = 6.0;
const PAD_X: f32 = 8.0;
/// Files and notes are searched from this many characters on.
const MIN_SEARCH_CHARS: usize = 2;
/// Photos from this many: two letters mean nothing to the photo model.
const MIN_PHOTO_CHARS: usize = 3;
/// The photo strip: square thumbnails, then a caption for the selected one.
const TILE: f32 = 100.0;
const TILE_GAP: f32 = 8.0;
const TILE_RADIUS: f32 = 6.0;
const STRIP_H: f32 = TILE + 8.0 + 30.0;
/// Thumbnails kept per launcher; each is a small GPU bitmap.
const MAX_THUMBS: usize = 36;
/// Enter before the apps or files have answered waits this long for them.
const ENTER_WAIT_S: f64 = 0.8;
/// After the runtime's consent window took the focus, the answer stays this long
/// before an unfocused launcher closes.
const NOTICE_S: f64 = 6.0;
/// The folder chip in the search box is at most this wide.
const CHIP_MAX_W: f32 = 220.0;

const ICON_APP: &str = "\u{E71D}";
const ICON_FILE: &str = "\u{E8A5}";
const ICON_FOLDER: &str = "\u{E8B7}";
const ICON_NOTE: &str = "\u{E70B}";
const ICON_PHOTO: &str = "\u{E91B}";
const ICON_ASSISTANT: &str = "\u{E8BD}";
const ICON_WEB: &str = "\u{E774}";
const ICON_ADD: &str = "\u{E710}";

/// Messages from the file search thread.
pub enum FilesEvent {
    Hits(u64, Vec<FileHit>),
    Unavailable(String),
}

/// Queries to the file search thread and its answers.
pub type FilesChannel = (Sender<(u64, String)>, Receiver<FilesEvent>);

/// Where results come from; `None` parts are switched off.
pub struct Sources {
    pub apps: Option<Receiver<Vec<AppEntry>>>,
    pub files: Option<FilesChannel>,
    pub notes: Option<Notes>,
    pub photos: Option<Photos>,
}

/// A photo's thumbnail on its way to the screen.
pub enum Thumbnail {
    Waiting,
    /// Pixels from the thumbnail thread; a bitmap at the next frame.
    Pixels(Thumb),
    Ready(ID2D1Bitmap1, f32, f32),
    /// The shell has none: a glyph instead.
    Missing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Meaning {
    /// Waiting for the runtime or the model.
    Loading,
    Warm,
    Off(String),
}

/// Wakes the window from a background thread.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The launcher's settings as it uses them: "Assistent fragen" only while the assistant
/// is switched on.
pub fn settings_of(config: &emberwick_core::config::Config) -> Settings {
    let mut s = config.launcher.clone();
    s.ask_assistant &= config.assistant.enabled;
    s
}

pub struct Setup<'a> {
    pub ipc: Option<&'a Ipc>,
    pub settings: Settings,
    pub folder: Option<PathBuf>,
    pub sources: Sources,
    /// For the threads the window starts itself (adding the folder, the notes search
    /// after that); `None` in snapshots.
    pub wake: Option<Wake>,
    pub max_h: f32,
    pub width: f32,
    pub query: Option<String>,
    /// The search box's font (larger than body text).
    pub font: Option<IDWriteTextFormat>,
}

pub struct Launcher<'a> {
    ipc: Option<&'a Ipc>,
    settings: Settings,
    folder: Option<PathBuf>,
    sources: Sources,
    wake: Option<Wake>,
    /// The folder's name in the search box, and how wide its chip was drawn.
    chip: Option<(String, f32)>,
    /// The runtime is asking the user whether to add the folder.
    adding: Option<Receiver<std::result::Result<String, String>>>,
    /// What came of it: the text, and whether it failed.
    notice: Option<(String, bool)>,
    /// An unfocused launcher closes then, once the notice was seen.
    close_at: Option<f64>,
    pub field: TextField,
    router: Router,
    w: f32,
    h: f32,
    max_h: f32,
    // What the sources have delivered.
    pub apps: Option<Vec<AppEntry>>,
    pub files: Vec<FileHit>,
    files_gen: u64,
    pub files_off: Option<String>,
    pub notes_words: (u64, Vec<NoteHit>),
    pub notes_meaning: (u64, Vec<NoteHit>),
    pub folders: Option<std::result::Result<Vec<Folder>, String>>,
    pub meaning: Meaning,
    pub photos: (u64, Vec<PhotoHit>),
    pub photo_folders: Option<std::result::Result<usize, String>>,
    pub photo_meaning: Meaning,
    pub thumbs: HashMap<PathBuf, Thumbnail>,
    scale: f32,
    // What is shown.
    query: String,
    generation: u64,
    pub groups: Vec<Group>,
    pub sel: Selection,
    hover: Option<usize>,
    rows: Vec<(Rect, usize)>,
    obsidian_chip: Option<Rect>,
    error: Option<String>,
    /// Enter pressed while a source still owes the answer to this query.
    pending_enter: Option<(How, f64)>,
    now: f64,
    labels: Labels,
    // Lifecycle.
    t0: Option<f64>,
    started: bool,
    focused: bool,
    had_focus: bool,
    closing: bool,
    seen_open: bool,
    pub demo: bool,
    prefill: Option<String>,
    // Measurements, ms since process start.
    pub first_apps_ms: Option<f64>,
    pub first_files_ms: Option<f64>,
    pub first_meaning_ms: Option<f64>,
    pub first_photos_ms: Option<f64>,
}

impl<'a> Launcher<'a> {
    pub fn new(s: Setup<'a>) -> Launcher<'a> {
        // The chip names the folder; the placeholder says what is searched.
        let placeholder = match &s.folder {
            Some(_) => tr!("Dateien und Notizen in diesem Ordner suchen", "Search files and notes in this folder"),
            None => tr!("Apps, Dateien und Notizen suchen", "Search apps, files and notes"),
        };
        let chip = s.folder.as_ref().map(|f| {
            let name = f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into_owned());
            (name, 0.0)
        });
        let mut field = TextField::new(placeholder).with_style(TextFieldStyle::Embedded);
        if let Some(f) = s.font {
            field = field.with_format(f);
        }
        Launcher {
            ipc: s.ipc,
            settings: s.settings,
            folder: s.folder,
            sources: s.sources,
            wake: s.wake,
            chip,
            adding: None,
            notice: None,
            close_at: None,
            field,
            router: Router::default(),
            w: s.width,
            h: SEARCH_H,
            max_h: s.max_h,
            apps: None,
            files: Vec::new(),
            files_gen: 0,
            files_off: None,
            notes_words: (0, Vec::new()),
            notes_meaning: (0, Vec::new()),
            folders: None,
            meaning: Meaning::Loading,
            photos: (0, Vec::new()),
            photo_folders: None,
            photo_meaning: Meaning::Loading,
            thumbs: HashMap::new(),
            scale: 1.0,
            query: String::new(),
            generation: 0,
            groups: Vec::new(),
            sel: Selection::default(),
            hover: None,
            rows: Vec::new(),
            obsidian_chip: None,
            error: None,
            pending_enter: None,
            now: 0.0,
            labels: Labels::default(),
            t0: None,
            started: false,
            focused: false,
            had_focus: false,
            closing: false,
            seen_open: false,
            demo: false,
            prefill: s.query,
            first_apps_ms: None,
            first_files_ms: None,
            first_meaning_ms: None,
            first_photos_ms: None,
        }
    }

    fn close(&mut self, cx: &mut Cx, why: &str) {
        if !self.closing {
            info!("Launcher schließt: {why}");
            self.closing = true;
        }
        cx.close();
    }

    fn widgets(&mut self) -> (&mut Router, Vec<&mut dyn Widget>) {
        (&mut self.router, vec![&mut self.field as &mut dyn Widget])
    }

    fn on_command(&mut self, cmd: Command, cx: &mut Cx) {
        match cmd {
            // The first is the one that started it; the hotkey again closes it.
            Command::OpenLauncher if !self.seen_open => self.seen_open = true,
            Command::OpenLauncher => self.close(cx, "Tastenkürzel"),
            Command::Quit => self.close(cx, "Befehl"),
            Command::ConfigChanged => {
                let loaded = emberwick_core::config::Config::load();
                self.settings = settings_of(&loaded.config);
                self.rebuild(false);
            }
            _ => {}
        }
    }

    fn now_ms() -> f64 {
        emberwick_ui::metrics::ms_since_process_start()
    }

    /// Takes in what the background threads found.
    fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.sources.apps {
            loop {
                match rx.try_recv() {
                    Ok(apps) => {
                        info!("Apps bereit: {} Programme ({:.0} ms seit Start)", apps.len(), Self::now_ms());
                        self.apps = Some(apps);
                        changed = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.sources.apps = None;
                        // Nothing came: no list to wait for.
                        self.apps.get_or_insert_with(Vec::new);
                        changed = true;
                        break;
                    }
                }
            }
        }
        if let Some((_, rx)) = &self.sources.files {
            while let Ok(e) = rx.try_recv() {
                match e {
                    FilesEvent::Hits(generation, hits) if generation >= self.files_gen => {
                        self.files_gen = generation;
                        self.files = hits;
                        changed = true;
                        if self.first_files_ms.is_none() && !self.files.is_empty() {
                            self.first_files_ms = Some(Self::now_ms());
                        }
                    }
                    FilesEvent::Hits(..) => {}
                    FilesEvent::Unavailable(why) => {
                        self.files_off = Some(why);
                        changed = true;
                    }
                }
            }
        }
        if let Some(notes) = &self.sources.notes {
            while let Ok(e) = notes.events.try_recv() {
                changed = true;
                match e {
                    NotesEvent::Folders(f) => {
                        if matches!(&f, Ok(list) if list.is_empty()) || f.is_err() {
                            self.meaning = Meaning::Off(String::new());
                        }
                        self.folders = Some(f);
                    }
                    NotesEvent::Hits {
                        generation,
                        semantic: true,
                        hits,
                    } if generation >= self.notes_meaning.0 => {
                        if self.first_meaning_ms.is_none() && !hits.is_empty() {
                            self.first_meaning_ms = Some(Self::now_ms());
                        }
                        self.notes_meaning = (generation, hits);
                    }
                    NotesEvent::Hits {
                        generation,
                        semantic: false,
                        hits,
                    } if generation >= self.notes_words.0 => self.notes_words = (generation, hits),
                    NotesEvent::Hits { .. } => {}
                    NotesEvent::Warm => self.meaning = Meaning::Warm,
                    NotesEvent::SemanticOff(why) => self.meaning = Meaning::Off(why),
                }
            }
        }
        if let Some(photos) = &self.sources.photos {
            while let Ok(e) = photos.events.try_recv() {
                changed = true;
                match e {
                    PhotosEvent::Folders(f) => {
                        if !matches!(f, Ok(n) if n > 0) {
                            self.photo_meaning = Meaning::Off(String::new());
                        }
                        self.photo_folders = Some(f);
                    }
                    PhotosEvent::Hits { generation, hits } if generation >= self.photos.0 => {
                        if self.first_photos_ms.is_none() && !hits.is_empty() {
                            self.first_photos_ms = Some(Self::now_ms());
                        }
                        self.photos = (generation, hits);
                    }
                    PhotosEvent::Hits { .. } => {}
                    PhotosEvent::Warm => self.photo_meaning = Meaning::Warm,
                    PhotosEvent::MeaningOff(why) => self.photo_meaning = Meaning::Off(why),
                    PhotosEvent::Thumb(t) => {
                        let slot = if t.bgra.is_empty() { Thumbnail::Missing } else { Thumbnail::Pixels(t.clone()) };
                        self.thumbs.insert(t.path, slot);
                    }
                }
            }
        }
        if let Some(rx) = &self.adding {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.adding = None;
                    if outcome.is_ok() {
                        self.restart_notes();
                    }
                    self.notice = Some(match outcome {
                        Ok(text) => (text, false),
                        Err(text) => (text, true),
                    });
                    if !self.focused {
                        self.close_at = Some(self.now + NOTICE_S);
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.adding = None;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Asks the runtime, on a thread of its own, to add `folder` to the notes search.
    /// The runtime asks the user in a window of its own and answers once they did;
    /// the launcher stays open meanwhile (closing it withdraws the question).
    fn start_adding(&mut self, folder: PathBuf, cx: &mut Cx) {
        let (tx, rx) = channel();
        let wake = self.wake.clone();
        let started = std::thread::Builder::new()
            .name("emberwick-add-folder".into())
            .spawn(move || {
                let _ = tx.send(notes::add_folder(&folder));
                if let Some(w) = wake {
                    w();
                }
            });
        if let Err(e) = started {
            warn!("Thread emberwick-add-folder startet nicht: {e}");
            return;
        }
        info!("Launcher: frage nach dem Ordner für die Notizsuche");
        self.adding = Some(rx);
        self.notice = None;
        self.error = None;
        self.rebuild(false);
        cx.redraw();
    }

    /// The notes search again, now that the folder is approved: a new `index.list`,
    /// and the current query once more.
    fn restart_notes(&mut self) {
        let Some(wake) = self.wake.clone() else {
            return;
        };
        if !self.settings.notes {
            return;
        }
        let n = Notes::start(self.folder.clone(), true, wake);
        let text = self.query.trim();
        if text.chars().count() >= MIN_SEARCH_CHARS {
            n.search(self.generation, text);
        }
        self.sources.notes = Some(n);
        self.folders = None;
        self.meaning = Meaning::Loading;
    }

    /// The offer to add the `--folder` to the notes search, while none of it, or only
    /// folders inside it, is approved.
    fn add_folder_offer(&self) -> Option<AddFolder> {
        let folder = self.folder.as_ref()?;
        let Some(Ok(approved)) = &self.folders else {
            return None;
        };
        if !self.settings.notes || self.adding.is_some() {
            return None;
        }
        match notes::coverage(folder, approved) {
            Coverage::Inside => None,
            c => Some(AddFolder {
                path: folder.clone(),
                partly: c == Coverage::Contains,
            }),
        }
    }

    fn on_query_changed(&mut self) {
        let q = self.field.text();
        if q == self.query {
            return;
        }
        self.query = q;
        self.generation += 1;
        self.pending_enter = None;
        self.error = None;
        self.notice = None;
        let text = self.query.trim().to_string();
        // One letter finds every file and every note: noise, and slow.
        if text.chars().count() < MIN_SEARCH_CHARS {
            self.files.clear();
            self.notes_words.1.clear();
            self.notes_meaning.1.clear();
        } else {
            if let Some((tx, _)) = &self.sources.files {
                let _ = tx.send((self.generation, text.clone()));
            }
            if let Some(n) = &self.sources.notes {
                n.search(self.generation, &text);
            }
        }
        if text.chars().count() < MIN_PHOTO_CHARS {
            self.photos.1.clear();
        } else if let Some(p) = &self.sources.photos {
            p.search(self.generation, &text);
        }
        self.rebuild(true);
    }

    /// Notes by meaning when they answer the newest query, plus what only the
    /// words found; by words alone while the meaning is still on its way.
    fn notes(&self) -> Vec<NoteHit> {
        let (mg, meaning) = (&self.notes_meaning.0, &self.notes_meaning.1);
        let (wg, words) = (&self.notes_words.0, &self.notes_words.1);
        if !meaning.is_empty() && mg >= wg {
            let mut out = meaning.clone();
            if mg == wg {
                out.extend(words.iter().filter(|w| !meaning.iter().any(|m| m.path == w.path)).cloned());
            }
            out
        } else {
            words.clone()
        }
    }

    pub fn rebuild(&mut self, new_query: bool) {
        let s = &self.settings;
        let none: Vec<AppEntry> = Vec::new();
        let apps = if s.apps { self.apps.as_ref().unwrap_or(&none) } else { &none };
        let files = if s.files { self.files.as_slice() } else { &[] };
        let notes = if s.notes { self.notes() } else { Vec::new() };
        let photos = if s.photos { self.photos.1.as_slice() } else { &[] };
        let extras = Extras {
            ask: s.ask_assistant,
            web: s.web_search,
            add_folders_hint: s.notes && matches!(&self.folders, Some(Ok(f)) if f.is_empty()) && self.folder.is_none(),
            add_folder: self.add_folder_offer(),
            now_ms: emberwick_core::time::now_ms(),
        };
        let mut groups = results::merge(&self.query, apps, files, &notes, photos, extras);
        fit(&mut groups, self.max_h - SEARCH_H - FOOTER_H - 2.0 * LIST_PAD - 1.0);
        if self.first_apps_ms.is_none() && groups.iter().any(|g| g.section == Section::Apps) {
            self.first_apps_ms = Some(Self::now_ms());
        }
        self.groups = groups;
        let flat = results::flat(&self.groups);
        self.sel.refresh(&flat, new_query);
        self.hover = None;
        self.request_thumbs();
    }

    fn shown_photos(&self) -> Vec<PathBuf> {
        self.groups
            .iter()
            .filter(|g| g.section == Section::Photos)
            .flat_map(|g| g.rows.iter())
            .filter_map(|r| match &r.target {
                Target::Photo { path } => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    /// Asks for the thumbnails of the shown photos that never came, once there is a
    /// photo among them not asked for yet.
    fn request_thumbs(&mut self) {
        let shown = self.shown_photos();
        if self.thumbs.len() > MAX_THUMBS {
            self.thumbs.retain(|p, _| shown.contains(p));
        }
        let Some(src) = &self.sources.photos else {
            return;
        };
        if !shown.iter().any(|p| !self.thumbs.contains_key(p)) {
            return;
        }
        let want: Vec<PathBuf> = shown
            .into_iter()
            .filter(|p| matches!(self.thumbs.get(p), None | Some(Thumbnail::Waiting)))
            .collect();
        for p in &want {
            self.thumbs.insert(p.clone(), Thumbnail::Waiting);
        }
        src.thumbnails(want, (self.tile() * self.scale).ceil() as i32);
    }

    /// Side of a thumbnail: six fit across.
    fn tile(&self) -> f32 {
        let n = results::PHOTO_TILES as f32;
        ((self.w - 40.0 - (n - 1.0) * TILE_GAP) / n).clamp(48.0, TILE)
    }

    /// The flat indices of the photo strip.
    fn photo_range(&self) -> Option<Range<usize>> {
        let mut start = 0;
        for g in &self.groups {
            if g.section == Section::Photos {
                return Some(start..start + g.rows.len());
            }
            start += g.rows.len();
        }
        None
    }

    fn photo_selected(&self) -> bool {
        self.photo_range().is_some_and(|r| r.contains(&self.sel.index))
    }

    /// The thumbnail's bitmap, made from its pixels at the first frame that shows it.
    fn bitmap(&mut self, gfx: &Gfx, path: &Path) -> Result<Option<(ID2D1Bitmap1, f32, f32)>> {
        let made = match self.thumbs.get(path) {
            Some(Thumbnail::Ready(b, w, h)) => return Ok(Some((b.clone(), *w, *h))),
            Some(Thumbnail::Pixels(t)) => {
                let b = gfx.create_bitmap(t.width, t.height, 96.0, D2D1_BITMAP_OPTIONS_NONE)?;
                // SAFETY: `bgra` holds `height` rows of `width` 32-bit pixels.
                unsafe { b.CopyFromMemory(None, t.bgra.as_ptr().cast(), t.width * 4)? };
                (b, t.width as f32, t.height as f32)
            }
            _ => return Ok(None),
        };
        self.thumbs
            .insert(path.to_path_buf(), Thumbnail::Ready(made.0.clone(), made.1, made.2));
        Ok(Some(made))
    }

    fn target_height(&self) -> f32 {
        if self.groups.is_empty() && self.status().is_none() {
            return SEARCH_H;
        }
        let list: f32 = self.groups.iter().map(group_height).sum();
        (SEARCH_H + 1.0 + 2.0 * LIST_PAD + list + FOOTER_H).min(self.max_h)
    }

    fn layout(&mut self) {
        let left = 52.0;
        let chip = self.chip.as_ref().map_or(0.0, |(_, w)| w + 12.0);
        self.field.set_rect(rect(left, 0.0, self.w - 20.0 - chip, SEARCH_H));
        self.rows.clear();
        let mut y = SEARCH_H + 1.0 + LIST_PAD;
        let mut i = 0;
        for g in &self.groups {
            if g.section != Section::Actions {
                y += HEADER_H;
            } else {
                y += 7.0;
            }
            if g.section == Section::Photos {
                let tile = self.tile();
                for k in 0..g.rows.len() {
                    let x = 20.0 + k as f32 * (tile + TILE_GAP);
                    self.rows.push((rect(x, y + 4.0, x + tile, y + 4.0 + tile), i));
                    i += 1;
                }
                y += STRIP_H;
                continue;
            }
            for r in &g.rows {
                let h = row_height(r);
                self.rows.push((rect(PAD_X, y, self.w - PAD_X, y + h), i));
                y += h;
                i += 1;
            }
        }
    }

    fn row_at(&self, p: windows_numerics::Vector2) -> Option<usize> {
        self.rows.iter().find(|(r, _)| r.contains(p)).map(|(_, i)| *i)
    }

    /// A source whose answer to the current query is still on its way and would
    /// change what Enter opens: the app list, or the file search.
    fn waiting(&self) -> bool {
        let q = self.query.trim();
        if q.is_empty() {
            return false;
        }
        let apps = self.settings.apps && self.apps.is_none() && self.sources.apps.is_some();
        let files = self.settings.files
            && self.sources.files.is_some()
            && self.files_off.is_none()
            && q.chars().count() >= MIN_SEARCH_CHARS
            && self.files_gen < self.generation;
        apps || files
    }

    fn enter(&mut self, how: How, cx: &mut Cx) {
        if !self.demo && self.waiting() {
            self.pending_enter = Some((how, self.now + ENTER_WAIT_S));
            cx.wake_at(self.now + ENTER_WAIT_S);
            return;
        }
        self.activate(how, cx);
    }

    fn activate(&mut self, how: How, cx: &mut Cx) {
        self.pending_enter = None;
        let flat = results::flat(&self.groups);
        let Some(row) = flat.get(self.sel.index) else {
            return;
        };
        let target = row.target.clone();
        if self.demo {
            return;
        }
        if let Target::AddFolder(folder) = target {
            self.start_adding(folder, cx);
            return;
        }
        // We hold the foreground; whatever opens next may take it.
        // SAFETY: plain call.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let done = match &target {
            Target::Ask(text) => match self.ipc.map(|i| i.ask_assistant(text)) {
                Some(Ok(())) => Ok(()),
                Some(Err(e)) => Err(e.to_string()),
                None => Err(tr!("Der Hintergrundprozess läuft nicht.", "The background process isn't running.").into()),
            },
            t => open::open(t, how),
        };
        match done {
            Ok(()) => self.close(cx, "geöffnet"),
            Err(e) => {
                warn!("Öffnen fehlgeschlagen: {e}");
                self.error = Some(format!("{} {e}", tr!("Öffnen fehlgeschlagen:", "Couldn't open it:")));
                cx.redraw();
            }
        }
    }

    /// Left side of the status line: what is still on its way or missing.
    fn status(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(e.clone());
        }
        if self.adding.is_some() {
            return Some(tr!(
                "Warte auf deine Zustimmung im Fenster von {runtime} …",
                "Waiting for your consent in the {runtime} window …",
                runtime = app::RUNTIME_DISPLAY_NAME
            ));
        }
        if let Some((text, _)) = &self.notice {
            return Some(text.clone());
        }
        if self.query.trim().is_empty() {
            return None;
        }
        if self.settings.notes {
            match &self.folders {
                Some(Err(_)) => {
                    return Some(tr!("Notizsuche nicht erreichbar", "Notes search unavailable").into());
                }
                Some(Ok(f)) if !f.is_empty() => {
                    if f.iter().any(|f| f.state != "ready") {
                        return Some(tr!("Notizen werden noch indexiert …", "Notes are still being indexed …").into());
                    }
                    match &self.meaning {
                        Meaning::Loading => {
                            return Some(tr!("Notizen nach Wörtern, Bedeutung lädt …", "Notes by words, meaning is loading …").into());
                        }
                        Meaning::Off(why) if !why.is_empty() => {
                            return Some(tr!("Notizen nur nach Wörtern", "Notes by words only").into());
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if self.settings.photos
            && self.query.trim().chars().count() >= MIN_PHOTO_CHARS
            && matches!(self.photo_folders, Some(Ok(n)) if n > 0)
            && self.photo_meaning == Meaning::Loading
        {
            return Some(tr!("Fotosuche lädt …", "Photo search is loading …").into());
        }
        if self.settings.files && self.files_off.is_some() {
            return Some(tr!("Dateisuche aus: Windows-Suche läuft nicht", "No file search: Windows Search isn't running").into());
        }
        None
    }

    fn text(&self, dc: &DrawCx, l: &IDWriteTextLayout, x: f32, y: f32, c: Color) {
        // SAFETY: drawing between BeginDraw/EndDraw of the host.
        unsafe {
            dc.gfx
                .dc
                .DrawTextLayout(v2(x, y), l, dc.gfx.solid(c), D2D1_DRAW_TEXT_OPTIONS_NONE)
        };
    }

    fn draw_row(&mut self, dc: &DrawCx, r: Rect, row: &Row, selected: bool, hovered: bool) -> Result<()> {
        let (gfx, th) = (dc.gfx, dc.theme);
        if selected || hovered {
            let fill = if selected { th.c.subtle_fill_secondary } else { th.c.subtle_fill_tertiary };
            gfx.fill_rrect(r, 5.0, fill);
        }
        if selected {
            let cy = (r.top + r.bottom) / 2.0;
            gfx.fill_rrect(rect(r.left, cy - 8.0, r.left + 3.0, cy + 8.0), 1.5, th.c.accent_fill);
        }
        let glyph = match row.icon {
            Icon::App => ICON_APP,
            Icon::File => ICON_FILE,
            Icon::Folder => ICON_FOLDER,
            Icon::Note => ICON_NOTE,
            Icon::Photo => ICON_PHOTO,
            Icon::Assistant => ICON_ASSISTANT,
            Icon::Web => ICON_WEB,
            Icon::Add => ICON_ADD,
        };
        let icon_c = match row.icon {
            Icon::Assistant | Icon::Add => th.c.accent_text,
            _ => th.c.text_secondary,
        };
        let (il, _, ih) = self.labels.get(gfx, 0, &dc.fonts.icon, glyph)?;
        let cy = (r.top + r.bottom) / 2.0;
        self.text(dc, &il, r.left + 14.0, cy - ih / 2.0, icon_c);
        let x = r.left + 44.0;
        // Right side first: the texts end where it begins.
        let mut right = r.right - 12.0;
        let vault = matches!(&row.target, Target::Note { vault: Some(_), .. });
        if selected && vault {
            let chip = format!("{}  ⇧↵", tr!("In Obsidian öffnen", "Open in Obsidian"));
            let (l, w, h) = self.labels.get(gfx, 1, &dc.fonts.caption, &chip)?;
            let c = rect(right - w - 16.0, cy - h / 2.0 - 4.0, right, cy + h / 2.0 + 4.0);
            gfx.fill_rrect(c, 4.0, th.c.control_fill);
            gfx.stroke_rrect(c, 4.0, th.c.control_stroke, 1.0);
            self.text(dc, &l, c.left + 8.0, cy - h / 2.0, th.c.text_primary);
            self.obsidian_chip = Some(c);
            right = c.left - 10.0;
        } else if selected && matches!(row.target, Target::File { .. } | Target::Note { .. }) {
            let (l, w, h) = self.labels.get(gfx, 1, &dc.fonts.caption, tr!("Strg+↵ Ordner", "Ctrl+↵ folder"))?;
            self.text(dc, &l, right - w, cy - h / 2.0, th.c.text_tertiary);
            right -= w + 12.0;
        } else if !row.meta.is_empty() {
            let (l, w, h) = self.labels.get(gfx, 1, &dc.fonts.caption, &row.meta)?;
            self.text(dc, &l, right - w, cy - h / 2.0, th.c.text_tertiary);
            right -= w + 12.0;
        }
        let max_w = (right - x).max(40.0);
        let title = fitted(gfx, &dc.fonts.body, &row.title, max_w)?;
        if row.detail.is_empty() {
            let h = text::metrics(&title).height;
            self.text(dc, &title, x, cy - h / 2.0, th.c.text_primary);
        } else {
            let detail = fitted(gfx, &dc.fonts.caption, &row.detail, max_w)?;
            self.text(dc, &title, x, r.top + 6.0, th.c.text_primary);
            self.text(dc, &detail, x, r.top + 27.0, th.c.text_secondary);
        }
        Ok(())
    }

    /// The photo strip at `top`: thumbnails, then what the selected one is.
    fn draw_strip(&mut self, dc: &DrawCx, top: f32, rows: &[Row], first: usize) -> Result<()> {
        let (gfx, th) = (dc.gfx, dc.theme);
        let tile = self.tile();
        for (k, row) in rows.iter().enumerate() {
            let Target::Photo { path } = &row.target else {
                continue;
            };
            let x = 20.0 + k as f32 * (tile + TILE_GAP);
            let r = rect(x, top + 4.0, x + tile, top + 4.0 + tile);
            let bitmap = self.bitmap(gfx, path)?;
            gfx.push_rounded_layer(r, TILE_RADIUS, 1.0)?;
            gfx.fill_rect(r, th.c.subtle_fill_secondary);
            match bitmap {
                Some((b, w, h)) => {
                    // Fills the square: the middle of a photo that is not one.
                    let side = w.min(h);
                    let src = rect((w - side) / 2.0, (h - side) / 2.0, (w + side) / 2.0, (h + side) / 2.0);
                    // SAFETY: drawing between BeginDraw/EndDraw of the host.
                    unsafe {
                        gfx.dc.DrawBitmap(
                            &b,
                            Some(&r),
                            1.0,
                            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                            Some(&src),
                            None,
                        )
                    };
                }
                None => {
                    let (il, iw, ih) = self.labels.get(gfx, 0, &dc.fonts.icon, ICON_PHOTO)?;
                    self.text(
                        dc,
                        &il,
                        (r.left + r.right - iw) / 2.0,
                        (r.top + r.bottom - ih) / 2.0,
                        th.c.text_tertiary,
                    );
                }
            }
            gfx.pop_layer();
            let i = first + k;
            if i == self.sel.index {
                gfx.stroke_rrect(inflate(r, 2.5), TILE_RADIUS + 2.5, th.c.accent_fill, 2.0);
            } else if self.hover == Some(i) {
                gfx.stroke_rrect(r, TILE_RADIUS, th.c.control_strong_stroke, 1.0);
            } else {
                gfx.stroke_rrect(r, TILE_RADIUS, th.c.card_stroke, 1.0);
            }
        }
        // The caption names the selected photo, else the best one.
        let selected = (first..first + rows.len()).contains(&self.sel.index);
        let Some(row) = rows.get(if selected { self.sel.index - first } else { 0 }) else {
            return Ok(());
        };
        let cy = top + 4.0 + tile + 8.0 + 13.0;
        let mut right = self.w - 20.0;
        if selected {
            let (l, w, h) = self.labels.get(gfx, 1, &dc.fonts.caption, tr!("Strg+↵ Ordner", "Ctrl+↵ folder"))?;
            self.text(dc, &l, right - w, cy - h / 2.0, th.c.text_tertiary);
            right -= w + 12.0;
        }
        let max_w = (right - 20.0).max(40.0);
        let title = fitted(gfx, &dc.fonts.caption, &row.title, max_w * 0.55)?;
        let m = text::metrics(&title);
        self.text(dc, &title, 20.0, cy - m.height / 2.0, th.c.text_primary);
        if !row.detail.is_empty() {
            let x = 20.0 + m.width + 10.0;
            let detail = fitted(gfx, &dc.fonts.caption, &row.detail, (right - x).max(20.0))?;
            let h = text::metrics(&detail).height;
            self.text(dc, &detail, x, cy - h / 2.0, th.c.text_secondary);
        }
        Ok(())
    }
}

impl Launcher<'_> {
    /// The folder the search is limited to, as a chip at the right end of the search
    /// box; returns its width.
    fn draw_chip(&mut self, dc: &DrawCx) -> Result<Option<f32>> {
        let Some((name, _)) = self.chip.clone() else {
            return Ok(None);
        };
        let (gfx, th) = (dc.gfx, dc.theme);
        let (il, iw, ih) = self.labels.get(gfx, 3, &dc.fonts.icon_small, ICON_FOLDER)?;
        let label = fitted(gfx, &dc.fonts.caption, &name, CHIP_MAX_W - iw - 28.0)?;
        let m = text::metrics(&label);
        let w = (12.0 + iw + 6.0 + m.width + 12.0).ceil();
        let (right, cy) = (self.w - 16.0, SEARCH_H / 2.0);
        let r = rect(right - w, cy - 14.0, right, cy + 14.0);
        gfx.fill_rrect(r, 14.0, th.c.control_fill);
        gfx.stroke_rrect(r, 14.0, th.c.control_stroke, 1.0);
        self.text(dc, &il, r.left + 12.0, cy - ih / 2.0, th.c.text_secondary);
        self.text(dc, &label, r.left + 12.0 + iw + 6.0, cy - m.height / 2.0, th.c.text_primary);
        Ok(Some(w))
    }
}

/// Removes rows until the list fits: from the longest section, never its last row.
fn fit(groups: &mut [Group], max: f32) {
    loop {
        let total: f32 = groups.iter().map(group_height).sum();
        if total <= max {
            return;
        }
        let longest = groups
            .iter_mut()
            // The strip keeps its height with fewer photos.
            .filter(|g| !matches!(g.section, Section::Actions | Section::Photos) && g.rows.len() > 1)
            .max_by_key(|g| g.rows.len());
        match longest {
            Some(g) => {
                g.rows.pop();
            }
            None => return,
        }
    }
}

fn row_height(r: &Row) -> f32 {
    if r.detail.is_empty() { ROW_H } else { ROW_DETAIL_H }
}

fn group_height(g: &Group) -> f32 {
    if g.section == Section::Photos {
        return HEADER_H + STRIP_H;
    }
    let head = if g.section == Section::Actions { 7.0 } else { HEADER_H };
    head + g.rows.iter().map(row_height).sum::<f32>()
}

/// One line, cut with an ellipsis to `max_w`.
fn fitted(gfx: &Gfx, fmt: &IDWriteTextFormat, s: &str, max_w: f32) -> Result<IDWriteTextLayout> {
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    };
    let wide = text::wide(s);
    // SAFETY: plain DirectWrite calls with valid arguments.
    unsafe {
        let l = gfx.dwrite.CreateTextLayout(&wide, fmt, max_w, 100.0)?;
        l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let sign = gfx.dwrite.CreateEllipsisTrimmingSign(fmt)?;
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            ..Default::default()
        };
        l.SetTrimming(&trim, &sign)?;
        Ok(l)
    }
}

/// Text layouts by format and content, reused across frames.
#[derive(Default)]
struct Labels(Vec<(u8, String, IDWriteTextLayout, f32, f32)>);

impl Labels {
    fn get(&mut self, gfx: &Gfx, id: u8, fmt: &IDWriteTextFormat, s: &str) -> Result<(IDWriteTextLayout, f32, f32)> {
        if let Some((_, _, l, w, h)) = self.0.iter().find(|(f, t, ..)| *f == id && t == s) {
            return Ok((l.clone(), *w, *h));
        }
        if self.0.len() > 96 {
            self.0.clear();
        }
        let l = text::label(gfx, fmt, s)?;
        self.0.push((id, s.to_string(), l.layout.clone(), l.width, l.height));
        Ok((l.layout, l.width, l.height))
    }
}

impl Scene for Launcher<'_> {
    fn input(&mut self, e: &Input, cx: &mut Cx) {
        if let Input::WindowFocus(f) = e {
            self.focused = *f;
            self.had_focus |= *f;
        }
        match e {
            Input::KeyDown { key, .. } if *key == VK_ESCAPE.0 => {
                self.close(cx, "Esc");
                return;
            }
            Input::KeyDown { key, .. } if *key == VK_DOWN.0 || *key == VK_UP.0 => {
                let flat = results::flat(&self.groups);
                let down = *key == VK_DOWN.0;
                match self.photo_range() {
                    // The strip is one line: up and down leave it.
                    Some(r) if r.contains(&self.sel.index) => {
                        if down && r.end < flat.len() {
                            self.sel.set(r.end, &flat);
                        } else if !down && r.start > 0 {
                            self.sel.set(r.start - 1, &flat);
                        }
                    }
                    // And enter it at its start.
                    Some(r) if !down && self.sel.index == r.end => self.sel.set(r.start, &flat),
                    _ if down => self.sel.down(&flat),
                    _ => self.sel.up(&flat),
                }
                cx.redraw();
                return;
            }
            Input::KeyDown { key, .. } if (*key == VK_LEFT.0 || *key == VK_RIGHT.0) && self.photo_selected() => {
                let flat = results::flat(&self.groups);
                if let Some(r) = self.photo_range() {
                    let i = self.sel.index;
                    let next = if *key == VK_LEFT.0 { i.saturating_sub(1).max(r.start) } else { (i + 1).min(r.end - 1) };
                    self.sel.set(next, &flat);
                }
                cx.redraw();
                return;
            }
            Input::KeyDown { key, mods, .. } if *key == VK_RETURN.0 => {
                let how = if mods.ctrl_only() {
                    How::Folder
                } else if mods.shift {
                    How::Obsidian
                } else {
                    How::Open
                };
                self.enter(how, cx);
                return;
            }
            Input::PointerMove { pos, .. } => {
                let h = self.row_at(*pos);
                if h != self.hover {
                    self.hover = h;
                    cx.redraw();
                }
            }
            Input::PointerLeave => {
                if self.hover.take().is_some() {
                    cx.redraw();
                }
            }
            Input::PointerDown { pos, .. } if pos.y > SEARCH_H => {
                if self.obsidian_chip.is_some_and(|c| c.contains(*pos)) {
                    self.activate(How::Obsidian, cx);
                    return;
                }
                if let Some(i) = self.row_at(*pos) {
                    let flat = results::flat(&self.groups);
                    self.sel.set(i, &flat);
                    self.activate(How::Open, cx);
                }
                return;
            }
            _ => {}
        }
        let (router, mut ws) = self.widgets();
        router.dispatch(e, &mut ws, cx);
        for a in std::mem::take(&mut cx.out.actions) {
            if let Action::TextChanged(_) = a {
                self.on_query_changed();
                cx.redraw();
            }
        }
    }

    fn update(&mut self, cx: &mut Cx) {
        self.t0.get_or_insert(cx.now);
        self.now = cx.now;
        self.scale = cx.scale;
        if !self.started {
            self.started = true;
            let id = self.field.id();
            let (router, mut ws) = self.widgets();
            router.set_focus(Some(id), &mut ws, cx);
            if let Some(q) = self.prefill.take() {
                self.field.set_text(&q);
                self.on_query_changed();
            }
        }
        if !self.demo {
            if let Some(ipc) = self.ipc {
                for cmd in ipc.take_commands() {
                    self.on_command(cmd, cx);
                }
            }
            if self.poll() {
                self.rebuild(false);
                cx.redraw();
            }
            if let Some((how, until)) = self.pending_enter
                && (!self.waiting() || cx.now >= until)
            {
                self.activate(how, cx);
            }
            // The consent window takes the focus: no reason to close while it asks.
            if let Some(at) = self.close_at {
                if self.focused {
                    self.close_at = None;
                } else if cx.now >= at {
                    self.close(cx, "Fokus verloren nach der Rückfrage");
                } else {
                    cx.wake_at(at);
                }
            } else if self.had_focus && !self.focused && !self.closing && self.adding.is_none() {
                self.close(cx, "Fokus verloren");
            }
        }
        let h = (self.target_height() * cx.scale).round() / cx.scale;
        if (h - self.h).abs() > 0.01 {
            self.h = h;
            cx.request_size(self.w, h);
        }
        self.layout();
        self.field.update(cx);
    }

    fn draw(&mut self, dc: &mut DrawCx) -> Result<()> {
        let (gfx, th): (&Gfx, &Theme) = (dc.gfx, dc.theme);
        let (il, _, ih) = self.labels.get(gfx, 0, &dc.fonts.icon, icon::SEARCH)?;
        self.text(dc, &il, 22.0, SEARCH_H / 2.0 - ih / 2.0, th.c.text_secondary);
        if let Some(w) = self.draw_chip(dc)? {
            // Measured only now: the field ends where the chip begins, from this frame on.
            if self.chip.as_ref().is_some_and(|(_, old)| (old - w).abs() > 0.5) {
                if let Some(c) = &mut self.chip {
                    c.1 = w;
                }
                self.layout();
            }
        }
        self.field.draw(dc)?;
        if self.h <= SEARCH_H + 1.0 {
            return Ok(());
        }
        gfx.fill_rect(rect(0.0, SEARCH_H, self.w, SEARCH_H + 1.0), th.c.divider);
        self.obsidian_chip = None;
        let groups = std::mem::take(&mut self.groups);
        let mut y = SEARCH_H + 1.0 + LIST_PAD;
        let mut i = 0;
        for g in &groups {
            if g.section == Section::Actions {
                gfx.fill_rect(rect(20.0, y + 3.0, self.w - 20.0, y + 4.0), th.c.divider);
                y += 7.0;
            } else {
                let (l, _, h) = self.labels.get(gfx, 2, &dc.fonts.caption, g.section.title())?;
                self.text(dc, &l, 20.0, y + HEADER_H - h - 4.0, th.c.text_secondary);
                y += HEADER_H;
            }
            if g.section == Section::Photos {
                self.draw_strip(dc, y, &g.rows, i)?;
                i += g.rows.len();
                y += STRIP_H;
                continue;
            }
            for r in &g.rows {
                let rr = rect(PAD_X, y, self.w - PAD_X, y + row_height(r));
                let selected = i == self.sel.index;
                let hovered = self.hover == Some(i);
                self.draw_row(dc, rr, r, selected, hovered)?;
                y += row_height(r);
                i += 1;
            }
        }
        self.groups = groups;
        // Status line.
        let top = self.h - FOOTER_H;
        gfx.fill_rect(rect(0.0, top, self.w, self.h), th.c.subtle_fill_tertiary);
        gfx.fill_rect(rect(0.0, top, self.w, top + 1.0), th.c.divider);
        let cy = top + FOOTER_H / 2.0;
        let hints = if self.photo_selected() {
            tr!("←→ Foto wählen   ↵ Öffnen   Esc Schließen", "←→ Pick a photo   ↵ Open   Esc Close")
        } else {
            tr!("↑↓ Auswählen   ↵ Öffnen   Esc Schließen", "↑↓ Select   ↵ Open   Esc Close")
        };
        let (l, w, h) = self.labels.get(gfx, 1, &dc.fonts.caption, hints)?;
        self.text(dc, &l, self.w - 16.0 - w, cy - h / 2.0, th.c.text_tertiary);
        if let Some(s) = self.status() {
            let failed = self.error.is_some() || (self.adding.is_none() && matches!(self.notice, Some((_, true))));
            let c = if failed { th.c.accent_text } else { th.c.text_secondary };
            let l = fitted(gfx, &dc.fonts.caption, &s, self.w - 48.0 - w)?;
            let h = text::metrics(&l).height;
            self.text(dc, &l, 16.0, cy - h / 2.0, c);
        }
        Ok(())
    }

    fn resized(&mut self, w: f32, h: f32, _cx: &mut Cx) {
        self.w = w;
        self.h = h;
        self.layout();
    }

    fn presence(&self, now: f64) -> Presence {
        let Some(t0) = self.t0 else {
            return Presence::VISIBLE;
        };
        let t = now - t0;
        if t >= 0.18 {
            return Presence::VISIBLE;
        }
        let p = (t / 0.18) as f32;
        let e = 1.0 - (1.0 - p) * (1.0 - p);
        Presence {
            opacity: (t / 0.08).min(1.0) as f32,
            scale: 0.98 + 0.02 * e,
            origin: v2(self.w / 2.0, 0.0),
            offset_y: -6.0 * (1.0 - e),
        }
    }

    fn close_requested(&mut self, cx: &mut Cx) {
        self.close(cx, "Fenster schließen");
    }

    fn focus_state(&self) -> (Option<emberwick_ui::widget::WidgetId>, bool) {
        (self.router.focus, false)
    }
}

impl Launcher<'_> {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Snapshots: the query as typed, without asking any source.
    pub fn set_query_for_demo(&mut self, q: &str) {
        self.query = q.to_string();
        self.generation += 1;
        self.rebuild(true);
    }

    pub fn set_error_for_demo(&mut self, e: &str) {
        self.error = Some(e.to_string());
    }

    /// Snapshots: selects the `n`th photo of the strip.
    pub fn select_photo_for_demo(&mut self, n: usize) {
        if let Some(r) = self.photo_range() {
            let flat = results::flat(&self.groups);
            self.sel.set((r.start + n).min(r.end - 1), &flat);
        }
    }

    /// Snapshots: the runtime is asking whether to add the folder.
    pub fn set_adding_for_demo(&mut self) {
        let (_, rx) = channel();
        self.adding = Some(rx);
        self.rebuild(false);
    }

    pub fn set_notice_for_demo(&mut self, text: &str, failed: bool) {
        self.notice = Some((text.to_string(), failed));
    }
}
