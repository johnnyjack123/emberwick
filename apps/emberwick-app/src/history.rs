//! History page: conversations grouped by date, full-text search, the conversation
//! view, export and deletion. The page follows the database: what the pill, the screen
//! search or a continued conversation ([`crate::reply`]) write shows up within a second.
//!
//! The SQLite connection is not `Send`, so it lives on the UI thread; every query
//! here is a single indexed lookup and takes milliseconds.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use emberwick_core::time::{self, LocalTime};
use emberwick_core::tr;
use emberwick_store::{
    Attachment, AttachmentKind, ConversationSummary, Cursor, History, Message, MessageStatus, Role,
    Source,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::markdown;
use crate::ui::{self, Severity};
use crate::{AppWindow, AttachmentRow, ChatMsg, ConvRow, HistoryState};

const PAGE: u32 = 60;
const SEARCH_LIMIT: u32 = 100;
/// How often the page asks whether another program wrote; a question to SQLite that
/// reads no table.
const POLL: Duration = Duration::from_secs(1);
/// While an answer streams into the open conversation.
const POLL_LIVE: Duration = Duration::from_millis(250);
/// An answer written to this recently is still growing.
const GROWING_MS: i64 = 30_000;

struct Ctl {
    db: Option<History>,
    rows: Rc<VecModel<ConvRow>>,
    loaded: Vec<ConversationSummary>,
    next: Option<Cursor>,
    query: String,
    selected: Option<i64>,
    messages: Vec<Message>,
    /// The rows of the open conversation, updated in place so the view keeps its scroll
    /// position while an answer grows.
    chat: Rc<VecModel<ChatMsg>>,
    attachments: Vec<Attachment>,
    search_timer: Timer,
    /// `PRAGMA data_version` when the page last read.
    version: i64,
    poll: Timer,
    /// "Erweiterte Metadaten": provider, tariff and tokens under answers.
    extended: bool,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

pub fn init(ui: &AppWindow, enabled: bool, extended: bool) {
    let state = ui.global::<HistoryState>();
    state.set_disabled(!enabled);
    let rows = Rc::new(VecModel::<ConvRow>::default());
    state.set_rows(ModelRc::from(rows.clone()));
    let chat = Rc::new(VecModel::<ChatMsg>::default());
    state.set_messages(ModelRc::from(chat.clone()));
    let db = match History::open_default() {
        Ok(db) => Some(db),
        Err(e) => {
            emberwick_core::error!("Verlauf nicht lesbar: {e}");
            state.set_error(
                tr!(
                    "Der Verlauf kann nicht geöffnet werden: {e}",
                    "Can't open the history: {e}",
                    e = e
                )
                .into(),
            );
            None
        }
    };
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            db,
            rows,
            loaded: Vec::new(),
            next: None,
            query: String::new(),
            selected: None,
            messages: Vec::new(),
            chat,
            attachments: Vec::new(),
            search_timer: Timer::default(),
            extended,
            version: 0,
            poll: Timer::default(),
        })
    });
    reload(ui);
    follow(ui, false);

    let w = ui.as_weak();
    state.on_search(move |query| {
        let w = w.clone();
        with(|c| {
            c.query = query.trim().to_string();
            // Typing fast should not run a query per key.
            c.search_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(150),
                move || {
                    if let Some(ui) = w.upgrade() {
                        reload(&ui);
                    }
                },
            );
        });
    });
    let w = ui.as_weak();
    state.on_select(move |id| select(&w.unwrap(), i64::from(id)));
    let w = ui.as_weak();
    state.on_load_more(move || load_more(&w.unwrap()));
    let w = ui.as_weak();
    state.on_delete_current(move || {
        let ui = w.unwrap();
        let title = ui.global::<HistoryState>().get_title();
        ui::confirm(
            &ui,
            tr!("Unterhaltung löschen?", "Delete conversation?"),
            &tr!(
                "„{title}“ wird mit allen Nachrichten und Bildern endgültig gelöscht.",
                "\"{title}\" will be permanently deleted with all its messages and images.",
                title = title
            ),
            tr!("Löschen", "Delete"),
            "delete-conversation",
        );
    });
    let w = ui.as_weak();
    state.on_clear_all(move || {
        let ui = w.unwrap();
        let total = ui.global::<HistoryState>().get_total();
        ui::confirm(
            &ui,
            tr!("Verlauf leeren?", "Clear history?"),
            &tr!(
                "{count} mit allen Nachrichten und Bildern werden endgültig gelöscht.",
                "{count} will be permanently deleted with all their messages and images.",
                count = count_text(total as u64)
            ),
            tr!("Verlauf leeren", "Clear history"),
            "clear-history",
        );
    });
    let w = ui.as_weak();
    state.on_export_current(move || export(&w.unwrap()));
    let w = ui.as_weak();
    state.on_copy_message(move |id| {
        let text = with(|c| {
            c.messages
                .iter()
                .find(|m| m.id == i64::from(id))
                .map(|m| m.content.clone())
        })
        .flatten();
        if let Some(text) = text {
            copy(
                &w.unwrap(),
                &text,
                tr!("Nachricht kopiert.", "Message copied."),
            );
        }
    });
    let w = ui.as_weak();
    state.on_copy_text(move |text| copy(&w.unwrap(), &text, tr!("Code kopiert.", "Code copied.")));
    let w = ui.as_weak();
    state.on_open_link(move |url| {
        if !emberwick_ui::clipboard::open_url(&url) {
            ui::toast(
                &w.unwrap(),
                tr!(
                    "Dieser Link kann nicht geöffnet werden.",
                    "Can't open this link."
                ),
                Severity::Warning,
            );
        }
    });
    let w = ui.as_weak();
    state.on_open_attachment(move |id| open_attachment(&w.unwrap(), i64::from(id)));
}

fn count_text(n: u64) -> String {
    if n == 1 {
        tr!("Eine Unterhaltung", "One conversation").into()
    } else {
        tr!(
            "{n} Unterhaltungen",
            "{n} conversations",
            n = emberwick_core::i18n::int(n)
        )
    }
}

fn copy(ui: &AppWindow, text: &str, done: &str) {
    match emberwick_ui::clipboard::set_text(text) {
        Ok(()) => ui::toast(ui, done, Severity::Success),
        Err(e) => ui::toast(
            ui,
            &tr!("Kopieren fehlgeschlagen: {e}", "Couldn't copy: {e}", e = e),
            Severity::Error,
        ),
    }
}

/// After the settings were saved: whether new conversations are kept.
pub fn set_enabled(ui: &AppWindow, enabled: bool) {
    ui.global::<HistoryState>().set_disabled(!enabled);
}

/// Follows the saved setting; the open conversation is shown again with it.
pub fn set_extended(ui: &AppWindow, extended: bool) {
    let reselect = with(|c| {
        let changed = c.extended != extended;
        c.extended = extended;
        if changed {
            // Every row is drawn anew.
            c.messages.clear();
        }
        c.selected.filter(|_| changed)
    })
    .flatten();
    if let Some(id) = reselect {
        select(ui, id);
    }
}

/// Shows the page in the current language after it changed.
pub fn relabel(ui: &AppWindow) {
    reload(ui);
    let selected = with(|c| {
        c.messages.clear();
        c.selected
    })
    .flatten();
    if let Some(id) = selected {
        select(ui, id);
    }
}

/// Re-reads the list (or the search results) from the start.
pub fn reload(ui: &AppWindow) {
    let state = ui.global::<HistoryState>();
    let result = with(|c| -> Result<(Vec<ConvRow>, u64, bool), String> {
        let Some(db) = &c.db else {
            return Ok((Vec::new(), 0, false));
        };
        c.version = db.data_version().map_err(|e| e.to_string())?;
        let total = db.conversation_count().map_err(|e| e.to_string())?;
        if c.query.is_empty() {
            // Pages loaded with "Weitere laden" stay loaded.
            let want = (c.loaded.len() as u32).clamp(PAGE, 500);
            let page = db.list(None, want).map_err(|e| e.to_string())?;
            c.loaded = page.items;
            c.next = page.next;
            Ok((
                list_rows(&c.loaded, c.next.is_some(), &LocalTime::now()),
                total,
                false,
            ))
        } else {
            let hits = db
                .search(&c.query, SEARCH_LIMIT)
                .map_err(|e| e.to_string())?;
            c.loaded.clear();
            c.next = None;
            let now = LocalTime::now();
            let mut rows = Vec::with_capacity(hits.len() + 1);
            if !hits.is_empty() {
                rows.push(header(&if hits.len() == 1 {
                    tr!("1 Treffer", "1 result").to_string()
                } else {
                    tr!("{n} Treffer", "{n} results", n = hits.len())
                }));
            }
            rows.extend(hits.iter().map(|h| ConvRow {
                kind: 1,
                id: h.conversation.id as i32,
                title: title_of(&h.conversation.title).into(),
                snippet: markdown::snippet(&h.snippet),
                time: short_time(h.conversation.updated_at, &now).into(),
                source: source_index(h.conversation.source),
            }));
            Ok((rows, total, true))
        }
    });
    let Some(result) = result else { return };
    match result {
        Ok((rows, total, searching)) => {
            let empty = rows.is_empty();
            with(|c| emberwick_fluent::rows::update_eq(&c.rows, rows));
            state.set_total(total.min(i32::MAX as u64) as i32);
            state.set_empty_text(
                if !empty {
                    ""
                } else if searching {
                    tr!("Keine Unterhaltung passt zu dieser Suche.", "No conversation matches this search.")
                } else {
                    tr!(
                        "Noch keine Unterhaltungen. Gespräche mit dem Assistenten erscheinen hier, auch Fragen zu einem Bildschirmausschnitt.",
                        "No conversations yet. Your chats with the assistant appear here, questions about part of the screen included."
                    )
                }
                .into(),
            );
            if with(|c| c.db.is_some()).unwrap_or(false) {
                state.set_error(SharedString::new());
            }
        }
        Err(e) => {
            emberwick_core::error!("Verlauf nicht lesbar: {e}");
            state.set_error(
                tr!(
                    "Der Verlauf kann nicht gelesen werden: {e}",
                    "Can't read the history: {e}",
                    e = e
                )
                .into(),
            );
        }
    }
    // The open conversation may be gone (purged, deleted elsewhere).
    let gone = with(|c| match (c.selected, &c.db) {
        (Some(id), Some(db)) => matches!(db.conversation(id), Ok(None)),
        _ => false,
    })
    .unwrap_or(false);
    if gone {
        clear_selection(ui);
    }
}

fn load_more(ui: &AppWindow) {
    let state = ui.global::<HistoryState>();
    state.set_busy(true);
    let result = with(|c| -> Result<(), String> {
        let (Some(db), Some(next)) = (&c.db, c.next) else {
            return Ok(());
        };
        let page = db.list(Some(next), PAGE).map_err(|e| e.to_string())?;
        c.loaded.extend(page.items);
        c.next = page.next;
        emberwick_fluent::rows::update_eq(&c.rows, list_rows(&c.loaded, c.next.is_some(), &LocalTime::now()));
        Ok(())
    });
    state.set_busy(false);
    if let Some(Err(e)) = result {
        state.set_error(
            tr!(
                "Der Verlauf kann nicht gelesen werden: {e}",
                "Can't read the history: {e}",
                e = e
            )
            .into(),
        );
    }
}

fn header(title: &str) -> ConvRow {
    ConvRow {
        kind: 0,
        id: -1,
        title: title.into(),
        ..Default::default()
    }
}

fn source_index(source: Source) -> i32 {
    match source {
        Source::Assist => 0,
        Source::Circle => 1,
    }
}

fn title_of(title: &str) -> String {
    let t = title.trim();
    if t.is_empty() {
        tr!("Ohne Titel", "Untitled").into()
    } else {
        t.to_string()
    }
}

fn list_rows(items: &[ConversationSummary], more: bool, now: &LocalTime) -> Vec<ConvRow> {
    let mut rows = Vec::with_capacity(items.len() + 8);
    let mut last_group = String::new();
    for s in items {
        let c = &s.conversation;
        let group = group_title(&LocalTime::from_unix_ms(c.updated_at), now);
        if group != last_group {
            rows.push(header(&group));
            last_group = group;
        }
        rows.push(ConvRow {
            kind: 1,
            // SQLite row ids of one user's conversations stay far below i32::MAX.
            id: c.id as i32,
            title: title_of(&c.title).into(),
            snippet: markdown::plain(&markdown::preview(&s.preview, 140)),
            time: short_time(c.updated_at, now).into(),
            source: source_index(c.source),
        });
    }
    if more {
        rows.push(ConvRow {
            kind: 2,
            id: -2,
            ..Default::default()
        });
    }
    rows
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn day_number(t: &LocalTime) -> i64 {
    let (y, m, d) = (i64::from(t.year), i64::from(t.month), i64::from(t.day));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn group_title(t: &LocalTime, now: &LocalTime) -> String {
    match day_number(now) - day_number(t) {
        i64::MIN..=0 => tr!("Heute", "Today").into(),
        1 => tr!("Gestern", "Yesterday").into(),
        2..=6 => tr!("Letzte 7 Tage", "Previous 7 days").into(),
        7..=29 => tr!("Letzte 30 Tage", "Previous 30 days").into(),
        _ => {
            let month = time::month_name(t.month);
            if t.year == now.year {
                month.into()
            } else {
                format!("{month} {}", t.year)
            }
        }
    }
}

fn short_time(ms: i64, now: &LocalTime) -> String {
    let t = LocalTime::from_unix_ms(ms);
    match day_number(now) - day_number(&t) {
        i64::MIN..=0 => format!("{:02}:{:02}", t.hour, t.minute),
        1 => tr!("Gestern", "Yesterday").into(),
        _ if t.year == now.year => t.day_month(),
        _ => t.date(),
    }
}

/// Title, meta line and attachments of one conversation.
type Loaded = (String, String, Vec<AttachmentRow>);

/// Asks the database whether another program wrote, and if so reads the list and the
/// open conversation again. `live`: an answer streams into the open conversation.
pub fn follow(ui: &AppWindow, live: bool) {
    let w = ui.as_weak();
    with(|c| {
        c.poll.start(TimerMode::Repeated, if live { POLL_LIVE } else { POLL }, move || {
            if let Some(ui) = w.upgrade() {
                poll(&ui);
            }
        })
    });
}

fn poll(ui: &AppWindow) {
    let changed = with(|c| match &c.db {
        Some(db) => db.data_version().is_ok_and(|v| v != c.version),
        None => false,
    })
    .unwrap_or(false);
    if !changed {
        return;
    }
    reload(ui);
    if let Some(id) = with(|c| c.selected).flatten() {
        select(ui, id);
    }
}

/// A question or answer of a conversation; a question with the screen text that went with it.
pub type Turn = (Role, String, Option<String>);

/// The open conversation, for continuing it: its id and its turns.
pub fn open_conversation() -> Option<(i64, Vec<Turn>)> {
    with(|c| {
        let id = c.selected?;
        let db = c.db.as_ref()?;
        let turns = c
            .messages
            .iter()
            .filter(|m| matches!(m.role, Role::User | Role::Assistant) && !m.content.trim().is_empty())
            .map(|m| {
                let screen = (m.role == Role::User)
                    .then(|| {
                        let a = c
                            .attachments
                            .iter()
                            .find(|a| a.message_id == Some(m.id) && a.kind == AttachmentKind::OcrText)?;
                        let path = db.attachment_path(&a.path).ok()?;
                        emberwick_core::files::read_to_string(path).ok()
                    })
                    .flatten();
                (m.role, m.content.clone(), screen)
            })
            .collect();
        Some((id, turns))
    })
    .flatten()
}

fn select(ui: &AppWindow, id: i64) {
    let state = ui.global::<HistoryState>();
    let loaded = with(|c| -> Result<Option<Loaded>, String> {
        let Some(db) = &c.db else { return Ok(None) };
        let Some(conv) = db.conversation(id).map_err(|e| e.to_string())? else {
            c.selected = None;
            return Ok(None);
        };
        let messages = db.messages(id).map_err(|e| e.to_string())?;
        let attachments = db.attachments(id).map_err(|e| e.to_string())?;
        let created = LocalTime::from_unix_ms(conv.created_at).display();
        let mut meta = format!("{} · {created}", conv.source.label());
        if let Some(model) = conv.model.as_deref().filter(|m| !m.is_empty()) {
            meta.push_str(" · ");
            meta.push_str(model);
        }
        let shown: Vec<Message> = messages.iter().filter(|m| m.role != Role::System).cloned().collect();
        // Rows of messages that did not change stay, so the view neither flickers nor
        // jumps while an answer grows.
        let before: Vec<Message> = if c.selected == Some(id) {
            c.messages.iter().filter(|m| m.role != Role::System).cloned().collect()
        } else {
            Vec::new()
        };
        for (i, m) in shown.iter().enumerate() {
            if before.get(i) == Some(m) && i < c.chat.row_count() {
                continue;
            }
            let row = chat_message(m, c.extended);
            if i < c.chat.row_count() {
                c.chat.set_row_data(i, row);
            } else {
                c.chat.push(row);
            }
        }
        while c.chat.row_count() > shown.len() {
            c.chat.remove(c.chat.row_count() - 1);
        }
        let files: Vec<AttachmentRow> = attachments
            .iter()
            .enumerate()
            .map(|(i, a)| AttachmentRow {
                id: a.id as i32,
                label: attachment_label(a, i).into(),
                image: a.kind != AttachmentKind::OcrText,
            })
            .collect();
        c.selected = Some(id);
        c.messages = messages;
        c.attachments = attachments;
        Ok(Some((title_of(&conv.title), meta, files)))
    });
    match loaded.unwrap_or(Ok(None)) {
        Ok(Some((title, meta, files))) => {
            if state.get_selected_id() != id as i32 {
                crate::reply::conversation_changed(ui);
            }
            state.set_selected_id(id as i32);
            state.set_title(title.into());
            state.set_meta(meta.into());
            state.set_attachments(ModelRc::new(VecModel::from(files)));
        }
        Ok(None) => clear_selection(ui),
        Err(e) => {
            clear_selection(ui);
            state.set_error(
                tr!(
                    "Die Unterhaltung kann nicht gelesen werden: {e}",
                    "Can't read the conversation: {e}",
                    e = e
                )
                .into(),
            );
        }
    }
}

fn clear_selection(ui: &AppWindow) {
    with(|c| {
        c.selected = None;
        c.messages.clear();
        c.chat.set_vec(Vec::new());
        c.attachments.clear();
    });
    let state = ui.global::<HistoryState>();
    state.set_selected_id(-1);
    state.set_attachments(ModelRc::default());
    crate::reply::conversation_changed(ui);
}

/// The line under a message (model, cost, time) and, for answers with
/// `extended`, the lines below it (provider, tariff, tokens).
fn meta_lines(m: &Message, extended: bool) -> (String, String) {
    let time = LocalTime::from_unix_ms(m.created_at);
    let time = format!("{:02}:{:02}", time.hour, time.minute);
    if m.role == Role::User {
        return (time, String::new());
    }
    let mut lines =
        emberwick_store::meta::describe(m.model.as_deref(), &m.usage, &m.meta, extended);
    if lines.is_empty() {
        return (time, String::new());
    }
    let first = lines.remove(0);
    (format!("{first} · {time}"), lines.join("\n"))
}

fn chat_message(m: &Message, extended: bool) -> ChatMsg {
    let user = m.role == Role::User;
    let blocks = if user {
        markdown::plain_blocks(&m.content)
    } else {
        markdown::blocks(&m.content)
    };
    let (meta, details) = meta_lines(m, extended);
    // A program still writes it (the pill, or this window); one that stopped long ago
    // ended without saying so.
    let growing = m.status == MessageStatus::Streaming && time::now_ms() - m.updated_at < GROWING_MS;
    let status = match m.status {
        MessageStatus::Done => "",
        MessageStatus::Streaming if growing => tr!("Antwortet …", "Answering…"),
        MessageStatus::Streaming => tr!("Antwort unvollständig", "Answer incomplete"),
        MessageStatus::Error => tr!("Fehler bei der Antwort", "Answer failed"),
        MessageStatus::Cancelled => tr!("Abgebrochen", "Cancelled"),
    };
    ChatMsg {
        id: m.id as i32,
        user,
        blocks: ModelRc::new(VecModel::from(blocks)),
        meta: meta.into(),
        details: details.into(),
        status: status.into(),
        growing,
    }
}

fn attachment_label(a: &Attachment, index: usize) -> String {
    let size = crate::models::human_size(a.size);
    format!("{} {} ({size})", a.kind.label(), index + 1)
}

fn open_attachment(ui: &AppWindow, id: i64) {
    let path: Option<PathBuf> = with(|c| {
        let a = c.attachments.iter().find(|a| a.id == id)?;
        c.db.as_ref()?.attachment_path(&a.path).ok()
    })
    .flatten();
    match path {
        // The default program opens the file itself; it gets only one this process may read.
        Some(p) if emberwick_core::files::is_file(&p) => {
            if !crate::win::open_file(&p) {
                ui::toast(
                    ui,
                    tr!(
                        "Die Datei kann nicht geöffnet werden.",
                        "Can't open the file."
                    ),
                    Severity::Warning,
                );
            }
        }
        _ => ui::toast(
            ui,
            tr!(
                "Die Datei ist nicht mehr vorhanden.",
                "The file no longer exists."
            ),
            Severity::Warning,
        ),
    }
}

fn export(ui: &AppWindow) {
    let data = with(|c| -> Option<Result<(String, String), String>> {
        let id = c.selected?;
        let db = c.db.as_ref()?;
        let title = db
            .conversation(id)
            .ok()
            .flatten()
            .map(|c| c.title)
            .unwrap_or_default();
        Some(
            db.export_markdown(id)
                .map(|md| (title, md))
                .map_err(|e| e.to_string()),
        )
    })
    .flatten();
    let (title, md) = match data {
        Some(Ok(d)) => d,
        Some(Err(e)) => {
            ui::toast(
                ui,
                &tr!("Export fehlgeschlagen: {e}", "Export failed: {e}", e = e),
                Severity::Error,
            );
            return;
        }
        None => return,
    };
    let owner = crate::win::hwnd(ui.window());
    let Some(path) =
        crate::win::save_markdown_dialog(owner, &crate::win::safe_file_name(&title_of(&title)))
    else {
        return;
    };
    match emberwick_core::files::write_user_file(&path, md.as_bytes()) {
        Ok(()) => ui::toast(
            ui,
            &tr!(
                "Exportiert nach {path}",
                "Exported to {path}",
                path = path.display()
            ),
            Severity::Success,
        ),
        Err(e) => ui::toast(
            ui,
            &tr!("Export fehlgeschlagen: {e}", "Export failed: {e}", e = e),
            Severity::Error,
        ),
    }
}

/// After the user confirmed "Unterhaltung löschen".
pub fn delete_confirmed(ui: &AppWindow) {
    let result = with(|c| -> Option<Result<bool, String>> {
        let id = c.selected?;
        Some(
            c.db.as_ref()?
                .delete_conversation(id)
                .map_err(|e| e.to_string()),
        )
    })
    .flatten();
    match result {
        Some(Ok(_)) => {
            clear_selection(ui);
            reload(ui);
            ui::toast(
                ui,
                tr!("Unterhaltung gelöscht.", "Conversation deleted."),
                Severity::Info,
            );
        }
        Some(Err(e)) => ui::toast(
            ui,
            &tr!("Löschen fehlgeschlagen: {e}", "Couldn't delete: {e}", e = e),
            Severity::Error,
        ),
        None => {}
    }
}

/// After the user confirmed "Verlauf leeren".
pub fn clear_confirmed(ui: &AppWindow) {
    let result = with(|c| {
        c.db.as_ref()
            .map(|db| db.delete_all().map_err(|e| e.to_string()))
    })
    .flatten();
    match result {
        Some(Ok(n)) => {
            emberwick_core::info!("Verlauf geleert ({n} Unterhaltungen)");
            clear_selection(ui);
            let state = ui.global::<HistoryState>();
            state.set_query(SharedString::new());
            with(|c| c.query.clear());
            reload(ui);
            ui::toast(
                ui,
                tr!("Verlauf geleert.", "History cleared."),
                Severity::Info,
            );
        }
        Some(Err(e)) => ui::toast(
            ui,
            &tr!("Leeren fehlgeschlagen: {e}", "Couldn't clear: {e}", e = e),
            Severity::Error,
        ),
        None => {}
    }
}

/// Deletes conversations past the retention period, on its own connection and
/// thread so the window appears without waiting. Refreshes the list if anything
/// was removed.
pub fn purge_in_background(ui: &AppWindow, retention_days: u32) {
    if retention_days == 0 {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = History::open_default().and_then(|db| db.purge_older_than(retention_days));
        match result {
            Ok(0) => {}
            Ok(n) => {
                emberwick_core::info!(
                    "{n} Unterhaltungen älter als {retention_days} Tage gelöscht"
                );
                let _ = weak.upgrade_in_event_loop(|ui| reload(&ui));
            }
            Err(e) => emberwick_core::warn!("Aufräumen des Verlaufs fehlgeschlagen: {e}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: u16, month: u16, day: u16) -> LocalTime {
        LocalTime {
            year,
            month,
            day,
            hour: 12,
            minute: 5,
            second: 0,
            millis: 0,
        }
    }

    #[test]
    fn answers_show_model_cost_and_on_request_the_details() {
        use emberwick_store::{AnswerMeta, CostSource, Usage};
        let mut m = Message {
            id: 1,
            conversation_id: 1,
            role: Role::Assistant,
            content: "Antwort".into(),
            reasoning: None,
            model: Some("deepseek/deepseek-v4.1-flash".into()),
            usage: Usage {
                prompt_tokens: Some(1312),
                completion_tokens: Some(57),
                cost: Some(0.00021),
                cost_source: Some(CostSource::Reported),
                ..Usage::default()
            },
            meta: AnswerMeta {
                service: Some("OpenRouter".into()),
                provider: Some("DeepInfra".into()),
                tariff: None,
            },
            status: MessageStatus::Done,
            created_at: 0,
            updated_at: 0,
        };
        let (meta, details) = meta_lines(&m, false);
        assert!(
            meta.starts_with("deepseek/deepseek-v4.1-flash · 0,00021 $ · "),
            "{meta}"
        );
        assert_eq!(details, "");
        let (_, details) = meta_lines(&m, true);
        assert_eq!(
            details,
            "Über OpenRouter bei DeepInfra\nTokens: 1.312 Eingabe · 57 Ausgabe"
        );

        // Answers from before the metadata: the model alone, as before.
        m.usage = Usage::default();
        m.meta = AnswerMeta::default();
        let (meta, details) = meta_lines(&m, true);
        assert!(
            meta.starts_with("deepseek/deepseek-v4.1-flash · "),
            "{meta}"
        );
        assert_eq!(details, "");
        m.role = Role::User;
        assert_eq!(meta_lines(&m, true).0.len(), 5, "time only");
    }

    #[test]
    fn day_numbers_count_across_months_and_years() {
        assert_eq!(day_number(&at(1970, 1, 1)), 0);
        assert_eq!(
            day_number(&at(2026, 3, 1)) - day_number(&at(2026, 2, 28)),
            1
        );
        assert_eq!(
            day_number(&at(2024, 3, 1)) - day_number(&at(2024, 2, 28)),
            2
        );
        assert_eq!(
            day_number(&at(2027, 1, 1)) - day_number(&at(2026, 12, 31)),
            1
        );
    }

    #[test]
    fn groups_read_naturally() {
        let now = at(2026, 12, 22);
        assert_eq!(group_title(&at(2026, 12, 22), &now), "Heute");
        assert_eq!(group_title(&at(2026, 12, 21), &now), "Gestern");
        assert_eq!(group_title(&at(2026, 12, 16), &now), "Letzte 7 Tage");
        assert_eq!(group_title(&at(2026, 11, 30), &now), "Letzte 30 Tage");
        assert_eq!(group_title(&at(2026, 3, 2), &now), "März");
        assert_eq!(group_title(&at(2025, 12, 24), &now), "Dezember 2025");
        let _en = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert_eq!(group_title(&at(2026, 12, 16), &now), "Previous 7 days");
        assert_eq!(group_title(&at(2025, 12, 24), &now), "December 2025");
    }
}
