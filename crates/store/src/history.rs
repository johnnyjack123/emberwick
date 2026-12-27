//! Conversation history in SQLite (`%LOCALAPPDATA%\Emberwick\history.db`).
//!
//! Attachments (screenshots, crops, OCR text) are files under the attachments folder;
//! the database stores their path relative to it, so the data folder can move.
//!
//! The worker and the client app may write at the same time, hence WAL mode and a
//! busy timeout. Timestamps are Unix milliseconds (UTC).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::meta::{AnswerMeta, CostSource, Tariff, TariffSource};
use crate::{Result, StoreError};
use emberwick_core::files;
use emberwick_core::time::{LocalTime, now_ms};
use emberwick_core::tr;

/// Wraps highlighted terms in [`SearchHit::snippet`]. Control characters cannot
/// collide with message text; the UI replaces them with its own styling.
pub const MARK_START: char = '\u{2}';
pub const MARK_END: char = '\u{3}';

const PREVIEW_CHARS: i64 = 160;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Which mode created a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Assist,
    Circle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStatus {
    /// Still receiving tokens (or the worker died while it was).
    Streaming,
    Done,
    Error,
    /// The user stopped the answer.
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Screenshot,
    Crop,
    OcrText,
}

macro_rules! sql_enum {
    ($ty:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $($ty::$variant => $text),+ }
            }

            fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some($ty::$variant),)+ _ => None }
            }
        }

        impl rusqlite::ToSql for $ty {
            fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
                Ok(self.as_str().into())
            }
        }

        impl rusqlite::types::FromSql for $ty {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                let text = value.as_str()?;
                $ty::parse(text).ok_or_else(|| rusqlite::types::FromSqlError::Other(
                    format!("unknown {} '{text}'", stringify!($ty)).into(),
                ))
            }
        }
    };
}

sql_enum!(Source { Assist = "assist", Circle = "circle" });
sql_enum!(Role { System = "system", User = "user", Assistant = "assistant" });
sql_enum!(MessageStatus { Streaming = "streaming", Done = "done", Error = "error", Cancelled = "cancelled" });
sql_enum!(AttachmentKind { Screenshot = "screenshot", Crop = "crop", OcrText = "ocr_text" });

impl Source {
    /// Label in the UI language, for the UI and exports.
    pub fn label(self) -> &'static str {
        match self {
            Source::Assist => emberwick_core::app::ASSISTANT.get(),
            Source::Circle => emberwick_core::app::SCREEN_SEARCH.get(),
        }
    }
}

impl AttachmentKind {
    pub fn label(self) -> &'static str {
        match self {
            AttachmentKind::Screenshot => tr!("Bildschirmfoto", "Screenshot"),
            AttachmentKind::Crop => tr!("Ausschnitt", "Selection"),
            AttachmentKind::OcrText => tr!("Erkannter Text", "Recognized text"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub id: i64,
    pub title: String,
    pub source: Source,
    pub model: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A row of the history list.
#[derive(Clone, Debug, PartialEq)]
pub struct ConversationSummary {
    pub conversation: Conversation,
    pub message_count: u32,
    /// Start of the latest non-system message.
    pub preview: String,
}

/// Token counts and price of one answer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// All input tokens, including those read from or written to a cache.
    pub prompt_tokens: Option<u32>,
    /// All output tokens, including reasoning.
    pub completion_tokens: Option<u32>,
    pub reasoning_tokens: Option<u32>,
    pub cached_tokens: Option<u32>,
    pub cache_write_tokens: Option<u32>,
    /// US dollars.
    pub cost: Option<f64>,
    /// `None` for answers stored before sources were recorded; those costs
    /// were all reported by OpenRouter.
    pub cost_source: Option<CostSource>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: i64,
    pub conversation_id: i64,
    pub role: Role,
    pub content: String,
    pub reasoning: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
    pub meta: AnswerMeta,
    pub status: MessageStatus,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Input for [`History::append_message`].
#[derive(Clone, Debug)]
pub struct NewMessage<'a> {
    pub role: Role,
    pub content: &'a str,
    pub reasoning: Option<&'a str>,
    pub model: Option<&'a str>,
    pub usage: Usage,
    pub meta: AnswerMeta,
    pub status: MessageStatus,
}

impl<'a> NewMessage<'a> {
    /// A finished message without metadata.
    pub fn new(role: Role, content: &'a str) -> Self {
        NewMessage {
            role,
            content,
            reasoning: None,
            model: None,
            usage: Usage::default(),
            meta: AnswerMeta::default(),
            status: MessageStatus::Done,
        }
    }

    /// An empty assistant answer that is about to stream in.
    pub fn streaming(model: Option<&'a str>) -> Self {
        NewMessage {
            model,
            status: MessageStatus::Streaming,
            ..NewMessage::new(Role::Assistant, "")
        }
    }
}

/// Changes for [`History::update_message`]; `None` keeps the stored value.
#[derive(Clone, Debug, Default)]
pub struct MessageUpdate<'a> {
    pub content: Option<&'a str>,
    pub reasoning: Option<&'a str>,
    /// The model that actually answered, if it differs from the request.
    pub model: Option<&'a str>,
    pub usage: Option<Usage>,
    pub meta: Option<&'a AnswerMeta>,
    pub status: Option<MessageStatus>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
    pub id: i64,
    pub conversation_id: i64,
    pub message_id: Option<i64>,
    pub kind: AttachmentKind,
    /// Relative to the attachments folder; see [`History::attachment_path`].
    pub path: String,
    pub mime: String,
    pub size: u64,
    pub created_at: i64,
}

/// Position in the history list for keyset pagination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub updated_at: i64,
    pub id: i64,
}

#[derive(Clone, Debug)]
pub struct Page {
    pub items: Vec<ConversationSummary>,
    /// Pass to the next [`History::list`] call; `None` on the last page.
    pub next: Option<Cursor>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub conversation: Conversation,
    /// The best matching message; `None` if only the title matched.
    pub message_id: Option<i64>,
    /// Excerpt with matches between [`MARK_START`] and [`MARK_END`].
    pub snippet: String,
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

type Migration = fn(&rusqlite::Transaction) -> rusqlite::Result<()>;

/// Applied in order; `PRAGMA user_version` holds how many have run. Never edit a
/// shipped step, append a new one.
const MIGRATIONS: &[Migration] = &[migration_1_tables, migration_2_fts, migration_3_answer_meta];

fn migration_1_tables(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE conversations (
            id          INTEGER PRIMARY KEY,
            title       TEXT    NOT NULL DEFAULT '',
            source      TEXT    NOT NULL CHECK (source IN ('assist', 'circle')),
            model       TEXT,
            created_at  INTEGER NOT NULL,
            updated_at  INTEGER NOT NULL
        );
        CREATE INDEX conversations_by_update ON conversations (updated_at DESC, id DESC);

        CREATE TABLE messages (
            id                INTEGER PRIMARY KEY,
            conversation_id   INTEGER NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
            role              TEXT    NOT NULL CHECK (role IN ('system', 'user', 'assistant')),
            content           TEXT    NOT NULL DEFAULT '',
            reasoning         TEXT,
            model             TEXT,
            prompt_tokens     INTEGER,
            completion_tokens INTEGER,
            reasoning_tokens  INTEGER,
            cost              REAL,
            status            TEXT    NOT NULL DEFAULT 'done'
                              CHECK (status IN ('streaming', 'done', 'error', 'cancelled')),
            created_at        INTEGER NOT NULL,
            updated_at        INTEGER NOT NULL
        );
        CREATE INDEX messages_by_conversation ON messages (conversation_id, id);

        CREATE TABLE attachments (
            id              INTEGER PRIMARY KEY,
            conversation_id INTEGER NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
            message_id      INTEGER REFERENCES messages (id) ON DELETE SET NULL,
            kind            TEXT    NOT NULL CHECK (kind IN ('screenshot', 'crop', 'ocr_text')),
            path            TEXT    NOT NULL,
            mime            TEXT    NOT NULL,
            size            INTEGER NOT NULL,
            created_at      INTEGER NOT NULL
        );
        CREATE INDEX attachments_by_conversation ON attachments (conversation_id);",
    )
}

/// Full-text index over message content. Skipped (search falls back to LIKE) if
/// the SQLite build lacks FTS5; the bundled build has it.
fn migration_2_fts(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    if !fts5_compiled(tx)? {
        return Ok(());
    }
    tx.execute_batch(
        "CREATE VIRTUAL TABLE messages_fts USING fts5(
            content,
            content = 'messages',
            content_rowid = 'id',
            tokenize = 'unicode61 remove_diacritics 2'
        );
        CREATE TRIGGER messages_fts_insert AFTER INSERT ON messages BEGIN
            INSERT INTO messages_fts (rowid, content) VALUES (new.id, new.content);
        END;
        CREATE TRIGGER messages_fts_delete AFTER DELETE ON messages BEGIN
            INSERT INTO messages_fts (messages_fts, rowid, content) VALUES ('delete', old.id, old.content);
        END;
        CREATE TRIGGER messages_fts_update AFTER UPDATE OF content ON messages BEGIN
            INSERT INTO messages_fts (messages_fts, rowid, content) VALUES ('delete', old.id, old.content);
            INSERT INTO messages_fts (rowid, content) VALUES (new.id, new.content);
        END;
        INSERT INTO messages_fts (messages_fts) VALUES ('rebuild');",
    )
}

/// Service, provider, tariff and the finer token counts of each answer.
/// Older rows keep NULL there and show what they have.
fn migration_3_answer_meta(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "ALTER TABLE messages ADD COLUMN cached_tokens INTEGER;
        ALTER TABLE messages ADD COLUMN cache_write_tokens INTEGER;
        ALTER TABLE messages ADD COLUMN cost_source TEXT CHECK (cost_source IN ('reported', 'estimated'));
        ALTER TABLE messages ADD COLUMN service TEXT;
        ALTER TABLE messages ADD COLUMN provider TEXT;
        ALTER TABLE messages ADD COLUMN price_input REAL;
        ALTER TABLE messages ADD COLUMN price_output REAL;
        ALTER TABLE messages ADD COLUMN price_cached REAL;
        ALTER TABLE messages ADD COLUMN price_source TEXT CHECK (price_source IN ('catalog', 'user'));",
    )
}

fn fts5_compiled(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
        r.get(0)
    })
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

pub struct History {
    conn: Connection,
    attachments_dir: PathBuf,
    fts: bool,
}

const CONVERSATION_COLUMNS: &str = "c.id, c.title, c.source, c.model, c.created_at, c.updated_at";
const MESSAGE_COLUMNS: &str = "id, conversation_id, role, content, reasoning, model, prompt_tokens, \
     completion_tokens, reasoning_tokens, cost, status, created_at, updated_at, cached_tokens, \
     cache_write_tokens, cost_source, service, provider, price_input, price_output, price_cached, price_source";
const ATTACHMENT_COLUMNS: &str =
    "id, conversation_id, message_id, kind, path, mime, size, created_at";

impl History {
    /// Opens the user's history in the data folder.
    pub fn open_default() -> Result<History> {
        Self::open(
            &emberwick_core::paths::history_db(),
            &emberwick_core::paths::attachments_dir(),
        )
    }

    /// Opens (and creates or upgrades) a history database.
    pub fn open(db_path: &Path, attachments_dir: &Path) -> Result<History> {
        if let Some(dir) = db_path.parent() {
            files::create_dirs(dir)?;
        }
        // SQLite opens the database and its side files itself.
        files::check_sqlite(db_path)?;
        let mut conn = Connection::open(db_path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // journal_mode answers with a row, so it cannot go through execute.
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        migrate(&mut conn)?;
        let fts = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'messages_fts'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        Ok(History {
            conn,
            attachments_dir: attachments_dir.to_path_buf(),
            fts,
        })
    }

    /// Changes whenever another connection commits (the pill, the screen search, the
    /// writer thread of a continued conversation): a check that costs no table read,
    /// so a page can ask often and reload only then.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.conn.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    /// Whether search uses the full-text index (otherwise a slower LIKE scan).
    pub fn has_full_text_search(&self) -> bool {
        self.fts
    }

    // -- conversations ------------------------------------------------------

    pub fn create_conversation(
        &self,
        source: Source,
        title: &str,
        model: Option<&str>,
    ) -> Result<i64> {
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO conversations (title, source, model, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![title, source, model, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn set_title(&self, id: i64, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE conversations SET title = ?2 WHERE id = ?1",
            params![id, title],
        )?;
        Ok(())
    }

    pub fn conversation(&self, id: i64) -> Result<Option<Conversation>> {
        let sql = format!("SELECT {CONVERSATION_COLUMNS} FROM conversations c WHERE c.id = ?1");
        Ok(self
            .conn
            .query_row(&sql, [id], conversation_from_row)
            .optional()?)
    }

    /// Newest first. Pass the previous page's `next` to continue.
    pub fn list(&self, after: Option<Cursor>, limit: u32) -> Result<Page> {
        let limit = limit.clamp(1, 500);
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS},
                (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id),
                (SELECT substr(m.content, 1, {PREVIEW_CHARS}) FROM messages m
                    WHERE m.conversation_id = c.id AND m.role != 'system'
                    ORDER BY m.id DESC LIMIT 1)
             FROM conversations c
             WHERE ?1 IS NULL OR (c.updated_at, c.id) < (?1, ?2)
             ORDER BY c.updated_at DESC, c.id DESC
             LIMIT ?3"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let items = stmt
            .query_map(
                params![after.map(|c| c.updated_at), after.map(|c| c.id), limit + 1],
                |row| {
                    Ok(ConversationSummary {
                        conversation: conversation_from_row(row)?,
                        message_count: row.get(6)?,
                        preview: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(paginate(items, limit as usize))
    }

    /// Deletes a conversation with its messages and attachment files.
    /// Returns whether it existed.
    pub fn delete_conversation(&self, id: i64) -> Result<bool> {
        let files = self.attachment_paths(id)?;
        let deleted = self
            .conn
            .execute("DELETE FROM conversations WHERE id = ?1", [id])?
            > 0;
        self.remove_files(id, &files);
        Ok(deleted)
    }

    /// Number of stored conversations.
    pub fn conversation_count(&self) -> Result<u64> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))?;
        Ok(n.max(0) as u64)
    }

    /// Deletes every conversation with its messages and attachment files.
    /// Returns how many were deleted.
    pub fn delete_all(&self) -> Result<usize> {
        let ids: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM conversations")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in &ids {
            self.delete_conversation(*id)?;
        }
        Ok(ids.len())
    }

    /// Deletes conversations not updated for `days` days (0 = keep everything).
    /// Returns how many were deleted.
    pub fn purge_older_than(&self, days: u32) -> Result<usize> {
        if days == 0 {
            return Ok(0);
        }
        let cutoff = now_ms() - i64::from(days) * 86_400_000;
        let ids: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM conversations WHERE updated_at < ?1")?
            .query_map([cutoff], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in &ids {
            self.delete_conversation(*id)?;
        }
        Ok(ids.len())
    }

    // -- messages -----------------------------------------------------------

    pub fn append_message(&self, conversation_id: i64, msg: &NewMessage) -> Result<i64> {
        let now = now_ms();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO messages (conversation_id, role, content, reasoning, model, prompt_tokens,
                completion_tokens, reasoning_tokens, cost, status, created_at, updated_at,
                cached_tokens, cache_write_tokens, cost_source, service, provider,
                price_input, price_output, price_cached, price_source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11,
                ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                conversation_id,
                msg.role,
                msg.content,
                msg.reasoning,
                msg.model,
                msg.usage.prompt_tokens,
                msg.usage.completion_tokens,
                msg.usage.reasoning_tokens,
                msg.usage.cost,
                msg.status,
                now,
                msg.usage.cached_tokens,
                msg.usage.cache_write_tokens,
                msg.usage.cost_source.map(CostSource::as_str),
                msg.meta.service,
                msg.meta.provider,
                msg.meta.tariff.map(|t| t.input),
                msg.meta.tariff.map(|t| t.output),
                msg.meta.tariff.and_then(|t| t.cached_input),
                msg.meta.tariff.map(|t| t.source.as_str()),
            ],
        )?;
        let id = tx.last_insert_rowid();
        touch(&tx, conversation_id, now)?;
        tx.commit()?;
        Ok(id)
    }

    /// Updates a message, typically while its answer streams in. Callers should
    /// throttle this (a few times per second): every content change re-indexes it.
    pub fn update_message(&self, id: i64, update: &MessageUpdate) -> Result<()> {
        let now = now_ms();
        let usage = update.usage;
        let meta = update.meta;
        let tariff = meta.and_then(|m| m.tariff);
        let tx = self.conn.unchecked_transaction()?;
        let changed = tx.execute(
            "UPDATE messages SET
                content            = COALESCE(?2, content),
                reasoning          = COALESCE(?3, reasoning),
                prompt_tokens      = CASE WHEN ?4 THEN ?5 ELSE prompt_tokens END,
                completion_tokens  = CASE WHEN ?4 THEN ?6 ELSE completion_tokens END,
                reasoning_tokens   = CASE WHEN ?4 THEN ?7 ELSE reasoning_tokens END,
                cost               = CASE WHEN ?4 THEN ?8 ELSE cost END,
                status             = COALESCE(?9, status),
                updated_at         = ?10,
                model              = COALESCE(?11, model),
                cached_tokens      = CASE WHEN ?4 THEN ?12 ELSE cached_tokens END,
                cache_write_tokens = CASE WHEN ?4 THEN ?13 ELSE cache_write_tokens END,
                cost_source        = CASE WHEN ?4 THEN ?14 ELSE cost_source END,
                service            = CASE WHEN ?15 THEN ?16 ELSE service END,
                provider           = CASE WHEN ?15 THEN ?17 ELSE provider END,
                price_input        = CASE WHEN ?15 THEN ?18 ELSE price_input END,
                price_output       = CASE WHEN ?15 THEN ?19 ELSE price_output END,
                price_cached       = CASE WHEN ?15 THEN ?20 ELSE price_cached END,
                price_source       = CASE WHEN ?15 THEN ?21 ELSE price_source END
             WHERE id = ?1",
            params![
                id,
                update.content,
                update.reasoning,
                usage.is_some(),
                usage.and_then(|u| u.prompt_tokens),
                usage.and_then(|u| u.completion_tokens),
                usage.and_then(|u| u.reasoning_tokens),
                usage.and_then(|u| u.cost),
                update.status,
                now,
                update.model,
                usage.and_then(|u| u.cached_tokens),
                usage.and_then(|u| u.cache_write_tokens),
                usage.and_then(|u| u.cost_source).map(CostSource::as_str),
                meta.is_some(),
                meta.and_then(|m| m.service.as_deref()),
                meta.and_then(|m| m.provider.as_deref()),
                tariff.map(|t| t.input),
                tariff.map(|t| t.output),
                tariff.and_then(|t| t.cached_input),
                tariff.map(|t| t.source.as_str()),
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::Invalid(tr!(
                "Nachricht {id} gibt es nicht",
                "Message {id} doesn't exist",
                id = id
            )));
        }
        tx.execute(
            "UPDATE conversations SET updated_at = ?2
             WHERE id = (SELECT conversation_id FROM messages WHERE id = ?1)",
            params![id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Messages of a conversation in order.
    pub fn messages(&self, conversation_id: i64) -> Result<Vec<Message>> {
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE conversation_id = ?1 ORDER BY id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([conversation_id], message_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn message(&self, id: i64) -> Result<Option<Message>> {
        let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1");
        Ok(self
            .conn
            .query_row(&sql, [id], message_from_row)
            .optional()?)
    }

    // -- attachments --------------------------------------------------------

    /// Stores `bytes` as a file and records it. The file name is derived from the
    /// row id, so concurrent writers cannot collide.
    pub fn add_attachment(
        &self,
        conversation_id: i64,
        message_id: Option<i64>,
        kind: AttachmentKind,
        mime: &str,
        bytes: &[u8],
    ) -> Result<Attachment> {
        let now = now_ms();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO attachments (conversation_id, message_id, kind, path, mime, size, created_at)
             VALUES (?1, ?2, ?3, '', ?4, ?5, ?6)",
            params![conversation_id, message_id, kind, mime, bytes.len() as i64, now],
        )?;
        let id = tx.last_insert_rowid();
        let rel = format!(
            "{conversation_id}/{id}-{}.{}",
            kind.as_str(),
            extension_for(mime)
        );
        let abs = self.attachment_path(&rel)?;
        if let Some(dir) = abs.parent() {
            files::create_dirs(dir)?;
        }
        files::write(&abs, bytes)?;
        let committed = tx
            .execute(
                "UPDATE attachments SET path = ?2 WHERE id = ?1",
                params![id, rel],
            )
            .and_then(|_| tx.commit());
        if let Err(e) = committed {
            let _ = files::delete_file(&abs);
            return Err(e.into());
        }
        Ok(Attachment {
            id,
            conversation_id,
            message_id,
            kind,
            path: rel,
            mime: mime.into(),
            size: bytes.len() as u64,
            created_at: now,
        })
    }

    pub fn attachments(&self, conversation_id: i64) -> Result<Vec<Attachment>> {
        let sql = format!(
            "SELECT {ATTACHMENT_COLUMNS} FROM attachments WHERE conversation_id = ?1 ORDER BY id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([conversation_id], attachment_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Absolute path of an attachment's stored relative path. The path comes from the
    /// database, so it is joined safely: it cannot leave the attachments folder.
    pub fn attachment_path(&self, relative: &str) -> Result<PathBuf> {
        Ok(files::safe_join(&self.attachments_dir, relative)?)
    }

    fn attachment_paths(&self, conversation_id: i64) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM attachments WHERE conversation_id = ?1")?;
        let rows = stmt.query_map([conversation_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Best effort: a file that cannot be removed now is only wasted space.
    fn remove_files(&self, conversation_id: i64, stored: &[String]) {
        for rel in stored.iter().filter(|r| !r.is_empty()) {
            if let Ok(path) = self.attachment_path(rel) {
                let _ = files::delete_file(path);
            }
        }
        let _ = files::delete_dir(self.attachments_dir.join(conversation_id.to_string()));
    }

    // -- search -------------------------------------------------------------

    /// Finds conversations whose messages or title contain all words of `query`
    /// (prefix match, case- and accent-insensitive). Best matches first.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>> {
        let limit = limit.clamp(1, 200) as usize;
        let words: Vec<&str> = query.split_whitespace().collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let mut hits = if self.fts {
            self.search_fts(&words, limit)?
        } else {
            self.search_like(query.trim(), limit)?
        };
        // Title-only matches come after content matches.
        let like = like_pattern(query.trim());
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS} FROM conversations c
             WHERE c.title LIKE ?1 ESCAPE '\\' ORDER BY c.updated_at DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        for conv in stmt.query_map(params![like, limit as i64], conversation_from_row)? {
            let conv = conv?;
            if !hits.iter().any(|h| h.conversation.id == conv.id) {
                let snippet = mark(&conv.title, query.trim());
                hits.push(SearchHit {
                    conversation: conv,
                    message_id: None,
                    snippet,
                });
            }
        }
        hits.truncate(limit);
        Ok(hits)
    }

    fn search_fts(&self, words: &[&str], limit: usize) -> Result<Vec<SearchHit>> {
        // Quote every word so FTS syntax in user input (AND, -, *, quotes) is literal.
        let fts_query = words
            .iter()
            .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" ");
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS}, m.id,
                snippet(messages_fts, 0, char(2), char(3), '…', 16)
             FROM messages_fts
             JOIN messages m ON m.id = messages_fts.rowid
             JOIN conversations c ON c.id = m.conversation_id
             WHERE messages_fts MATCH ?1
             ORDER BY bm25(messages_fts)
             LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        // Over-fetch: several messages of one conversation collapse into one hit.
        let rows = stmt.query_map(params![fts_query, (limit * 4) as i64], |row| {
            Ok(SearchHit {
                conversation: conversation_from_row(row)?,
                message_id: Some(row.get(6)?),
                snippet: row.get(7)?,
            })
        })?;
        let mut hits: Vec<SearchHit> = Vec::new();
        for hit in rows {
            let hit = hit?;
            if !hits
                .iter()
                .any(|h| h.conversation.id == hit.conversation.id)
            {
                hits.push(hit);
            }
        }
        Ok(hits)
    }

    fn search_like(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS}, m.id, m.content
             FROM messages m JOIN conversations c ON c.id = m.conversation_id
             WHERE m.content LIKE ?1 ESCAPE '\\'
             ORDER BY c.updated_at DESC, m.id DESC
             LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![like_pattern(query), (limit * 4) as i64], |row| {
            let content: String = row.get(7)?;
            Ok(SearchHit {
                conversation: conversation_from_row(row)?,
                message_id: Some(row.get(6)?),
                snippet: mark(&excerpt(&content, query), query),
            })
        })?;
        let mut hits: Vec<SearchHit> = Vec::new();
        for hit in rows {
            let hit = hit?;
            if !hits
                .iter()
                .any(|h| h.conversation.id == hit.conversation.id)
            {
                hits.push(hit);
            }
        }
        Ok(hits)
    }

    // -- export -------------------------------------------------------------

    /// The conversation as a Markdown document, headings in the UI language.
    pub fn export_markdown(&self, conversation_id: i64) -> Result<String> {
        let conv = self.conversation(conversation_id)?.ok_or_else(|| {
            StoreError::Invalid(tr!(
                "Unterhaltung {id} gibt es nicht",
                "Conversation {id} doesn't exist",
                id = conversation_id
            ))
        })?;
        let messages = self.messages(conversation_id)?;
        let attachments = self.attachments(conversation_id)?;

        let mut out = String::new();
        let title = if conv.title.trim().is_empty() {
            tr!("Unterhaltung", "Conversation")
        } else {
            conv.title.trim()
        };
        let _ = writeln!(out, "# {title}\n");
        let mut meta = vec![
            conv.source.label().to_string(),
            LocalTime::from_unix_ms(conv.created_at).display(),
        ];
        if let Some(model) = conv.model.as_deref().filter(|m| !m.is_empty()) {
            meta.push(format!("`{model}`"));
        }
        let _ = writeln!(out, "*{}*\n", meta.join(" · "));

        for msg in messages.iter().filter(|m| m.role != Role::System) {
            let who = match msg.role {
                Role::User => tr!("Du", "You"),
                _ => emberwick_core::app::ASSISTANT.get(),
            };
            let _ = writeln!(out, "## {who}\n");
            let body = msg.content.trim();
            let _ = writeln!(
                out,
                "{}\n",
                if body.is_empty() {
                    tr!("*(leer)*", "*(empty)*")
                } else {
                    body
                }
            );
            match msg.status {
                MessageStatus::Cancelled => {
                    out.push_str(tr!("*(abgebrochen)*\n\n", "*(cancelled)*\n\n"))
                }
                MessageStatus::Error => {
                    out.push_str(tr!("*(fehlgeschlagen)*\n\n", "*(failed)*\n\n"))
                }
                MessageStatus::Streaming => {
                    out.push_str(tr!("*(unvollständig)*\n\n", "*(incomplete)*\n\n"))
                }
                MessageStatus::Done => {}
            }
        }

        if !attachments.is_empty() {
            let list: Vec<String> = attachments
                .iter()
                .map(|a| format!("{} ({})", a.kind.label(), human_size(a.size)))
                .collect();
            let _ = writeln!(
                out,
                "{}",
                tr!(
                    "---\n\n*Anhänge: {list}*",
                    "---\n\n*Attachments: {list}*",
                    list = list.join(", ")
                )
            );
        }
        Ok(out.trim_end().to_string() + "\n")
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn migrate(conn: &mut Connection) -> Result<()> {
    let supported = MIGRATIONS.len() as u32;
    loop {
        // IMMEDIATE takes the write lock up front, so two processes opening a fresh
        // database cannot both run the same step.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > supported {
            return Err(StoreError::SchemaTooNew {
                found: version,
                supported,
            });
        }
        if version == supported {
            return Ok(());
        }
        MIGRATIONS[version as usize](&tx)?;
        tx.pragma_update(None, "user_version", version + 1)?;
        tx.commit()?;
    }
}

fn touch(conn: &Connection, conversation_id: i64, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE conversations SET updated_at = ?2 WHERE id = ?1",
        params![conversation_id, now],
    )?;
    Ok(())
}

fn paginate(mut items: Vec<ConversationSummary>, limit: usize) -> Page {
    let next = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|s| Cursor {
            updated_at: s.conversation.updated_at,
            id: s.conversation.id,
        })
    } else {
        None
    };
    Page { items, next }
}

fn conversation_from_row(row: &Row) -> rusqlite::Result<Conversation> {
    Ok(Conversation {
        id: row.get(0)?,
        title: row.get(1)?,
        source: row.get(2)?,
        model: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

fn message_from_row(row: &Row) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get(0)?,
        conversation_id: row.get(1)?,
        role: row.get(2)?,
        content: row.get(3)?,
        reasoning: row.get(4)?,
        model: row.get(5)?,
        usage: Usage {
            prompt_tokens: row.get(6)?,
            completion_tokens: row.get(7)?,
            reasoning_tokens: row.get(8)?,
            cached_tokens: row.get(13)?,
            cache_write_tokens: row.get(14)?,
            cost: row.get(9)?,
            cost_source: row
                .get::<_, Option<String>>(15)?
                .as_deref()
                .and_then(CostSource::parse),
        },
        meta: AnswerMeta {
            service: row.get(16)?,
            provider: row.get(17)?,
            tariff: tariff_from_row(row)?,
        },
        status: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

fn tariff_from_row(row: &Row) -> rusqlite::Result<Option<Tariff>> {
    let (input, output): (Option<f64>, Option<f64>) = (row.get(18)?, row.get(19)?);
    let source = row
        .get::<_, Option<String>>(21)?
        .as_deref()
        .and_then(TariffSource::parse);
    Ok(match (input, output, source) {
        (Some(input), Some(output), Some(source)) => Some(Tariff {
            input,
            output,
            cached_input: row.get(20)?,
            source,
        }),
        _ => None,
    })
}

fn attachment_from_row(row: &Row) -> rusqlite::Result<Attachment> {
    Ok(Attachment {
        id: row.get(0)?,
        conversation_id: row.get(1)?,
        message_id: row.get(2)?,
        kind: row.get(3)?,
        path: row.get(4)?,
        mime: row.get(5)?,
        size: row.get::<_, i64>(6)? as u64,
        created_at: row.get(7)?,
    })
}

fn extension_for(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "text/plain" | "text/plain; charset=utf-8" => "txt",
        "application/json" => "json",
        _ => "bin",
    }
}

fn like_pattern(query: &str) -> String {
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// About 120 characters around the first case-insensitive match.
fn excerpt(text: &str, query: &str) -> String {
    const CONTEXT: usize = 50;
    let lower = text.to_lowercase();
    let chars: Vec<char> = text.chars().collect();
    // Lowercasing can change byte lengths, so map the match back via char counts.
    let start_char = lower
        .find(&query.to_lowercase())
        .map(|byte| lower[..byte].chars().count())
        .unwrap_or(0)
        .min(chars.len());
    let to = (start_char + query.chars().count() + CONTEXT).min(chars.len());
    let from = start_char.saturating_sub(CONTEXT).min(to);
    let mut out: String = chars[from..to].iter().collect();
    if from > 0 {
        out.insert(0, '…');
    }
    if to < chars.len() {
        out.push('…');
    }
    out
}

/// Wraps case-insensitive occurrences of `query` in highlight marks.
fn mark(text: &str, query: &str) -> String {
    if query.is_empty() {
        return text.to_string();
    }
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        if lower[i..].starts_with(&needle) {
            out.push(MARK_START);
            out.extend(&chars[i..i + needle.len()]);
            out.push(MARK_END);
            i += needle.len();
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => {
            format!(
                "{} MB",
                emberwick_core::i18n::fixed(b as f64 / (1024.0 * 1024.0), 1)
            )
        }
        b if b >= 1024 => format!("{} KB", b.div_ceil(1024)),
        b => format!("{b} B"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use emberwick_core::files::TestDir;

    struct TempDir(TestDir);
    impl TempDir {
        fn new(tag: &str) -> TempDir {
            TempDir(TestDir::new(&format!("history-{tag}")))
        }
        fn path(&self) -> &Path {
            self.0.path()
        }
        fn open(&self) -> History {
            History::open(&self.path().join("history.db"), &self.path().join("attachments")).unwrap()
        }
    }

    fn gone(p: impl AsRef<Path>) -> bool {
        !files::exists(p).unwrap()
    }

    fn conversation_with(h: &History, title: &str, user: &str, answer: &str) -> i64 {
        let id = h
            .create_conversation(Source::Assist, title, Some("m/x"))
            .unwrap();
        h.append_message(id, &NewMessage::new(Role::User, user))
            .unwrap();
        h.append_message(id, &NewMessage::new(Role::Assistant, answer))
            .unwrap();
        id
    }

    #[test]
    fn writes_of_other_connections_change_the_data_version() {
        let dir = TempDir::new("data-version");
        let reader = dir.open();
        let writer = dir.open();
        let before = reader.data_version().unwrap();
        assert_eq!(reader.data_version().unwrap(), before, "nothing happened");
        conversation_with(&writer, "Eins", "Frage", "Antwort");
        let after = reader.data_version().unwrap();
        assert_ne!(after, before);
        // Its own writes don't count: the page knows about them.
        conversation_with(&reader, "Zwei", "Frage", "Antwort");
        assert_eq!(reader.data_version().unwrap(), after);
    }

    #[test]
    fn delete_all_removes_everything_and_counts() {
        let dir = TempDir::new("delete-all");
        let h = dir.open();
        let a = conversation_with(&h, "Eins", "Frage", "Antwort");
        conversation_with(&h, "Zwei", "Noch eine", "Antwort");
        h.add_attachment(a, None, AttachmentKind::Crop, "image/png", b"png")
            .unwrap();
        assert_eq!(h.conversation_count().unwrap(), 2);
        assert_eq!(h.delete_all().unwrap(), 2);
        assert_eq!(h.conversation_count().unwrap(), 0);
        assert!(h.search("Frage", 10).unwrap().is_empty());
        assert!(gone(dir.path().join("attachments").join(a.to_string())));
    }

    #[test]
    fn schema_is_created_once_and_reopens() {
        let dir = TempDir::new("schema");
        {
            let h = dir.open();
            assert!(h.has_full_text_search(), "bundled SQLite must have FTS5");
            let version: u32 = h
                .conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(version, MIGRATIONS.len() as u32);
            let mode: String = h
                .conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            conversation_with(&h, "a", "b", "c");
        }
        let h = dir.open();
        assert_eq!(h.list(None, 10).unwrap().items.len(), 1);
    }

    #[test]
    fn answers_from_schema_2_stay_readable() {
        let dir = TempDir::new("v2");
        let path = dir.path().join("history.db");
        {
            files::check_sqlite(&path).unwrap();
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            migration_1_tables(&tx).unwrap();
            migration_2_fts(&tx).unwrap();
            tx.pragma_update(None, "user_version", 2).unwrap();
            tx.execute_batch(
                "INSERT INTO conversations (title, source, model, created_at, updated_at)
                    VALUES ('Alt', 'assist', 'x/y', 1, 1);
                 INSERT INTO messages (conversation_id, role, content, model, prompt_tokens,
                    completion_tokens, reasoning_tokens, cost, created_at, updated_at)
                    VALUES (1, 'assistant', 'Alte Antwort', 'x/y', 100, 20, 5, 0.0012, 1, 1);",
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let h = dir.open();
        let m = &h.messages(1).unwrap()[0];
        assert_eq!(m.content, "Alte Antwort");
        assert_eq!(m.usage.cost, Some(0.0012));
        assert_eq!((m.usage.cached_tokens, m.usage.cost_source), (None, None));
        assert_eq!(m.meta, AnswerMeta::default());
        assert_eq!(
            crate::meta::describe(m.model.as_deref(), &m.usage, &m.meta, false),
            ["x/y · 0,0012 $"]
        );
        assert_eq!(h.search("Antwort", 5).unwrap().len(), 1, "index survives");
    }

    #[test]
    fn newer_schema_is_refused() {
        let dir = TempDir::new("newer");
        dir.open()
            .conn
            .pragma_update(None, "user_version", 99)
            .unwrap();
        let err = History::open(&dir.path().join("history.db"), dir.path())
            .err()
            .unwrap();
        assert!(
            matches!(err, StoreError::SchemaTooNew { found: 99, .. }),
            "{err}"
        );
    }

    #[test]
    fn streaming_updates_and_usage() {
        let dir = TempDir::new("stream");
        let h = dir.open();
        let conv = h
            .create_conversation(Source::Assist, "", Some("deepseek/deepseek-v4.1-flash"))
            .unwrap();
        h.append_message(conv, &NewMessage::new(Role::User, "Wie spät ist es?"))
            .unwrap();
        let answer = h
            .append_message(
                conv,
                &NewMessage::streaming(Some("deepseek/deepseek-v4.1-flash")),
            )
            .unwrap();

        h.update_message(
            answer,
            &MessageUpdate {
                content: Some("Es ist"),
                ..Default::default()
            },
        )
        .unwrap();
        let m = h.message(answer).unwrap().unwrap();
        assert_eq!(
            (m.content.as_str(), m.status),
            ("Es ist", MessageStatus::Streaming)
        );

        let usage = Usage {
            prompt_tokens: Some(12),
            completion_tokens: Some(5),
            reasoning_tokens: None,
            cached_tokens: Some(8),
            cache_write_tokens: None,
            cost: Some(0.0001),
            cost_source: Some(CostSource::Reported),
        };
        let meta = AnswerMeta {
            service: Some("OpenRouter".into()),
            provider: Some("DeepInfra".into()),
            tariff: Some(Tariff {
                input: 0.034,
                output: 0.6,
                cached_input: None,
                source: TariffSource::Catalog,
            }),
        };
        h.update_message(
            answer,
            &MessageUpdate {
                content: Some("Es ist 12 Uhr."),
                reasoning: Some("Uhr ablesen"),
                model: Some("deepseek/deepseek-v4.1-flash-20261101"),
                usage: Some(usage),
                meta: Some(&meta),
                status: Some(MessageStatus::Done),
            },
        )
        .unwrap();
        let m = h.message(answer).unwrap().unwrap();
        assert_eq!(m.content, "Es ist 12 Uhr.");
        assert_eq!(m.reasoning.as_deref(), Some("Uhr ablesen"));
        assert_eq!(
            m.model.as_deref(),
            Some("deepseek/deepseek-v4.1-flash-20261101")
        );
        assert_eq!(m.usage, usage);
        assert_eq!(m.meta, meta);
        assert_eq!(m.status, MessageStatus::Done);

        // A later partial update keeps what it does not mention.
        h.update_message(
            answer,
            &MessageUpdate {
                status: Some(MessageStatus::Cancelled),
                ..Default::default()
            },
        )
        .unwrap();
        let m = h.message(answer).unwrap().unwrap();
        assert_eq!((m.content.as_str(), m.usage), ("Es ist 12 Uhr.", usage));
        assert_eq!(m.meta, meta);

        let all = h.messages(conv).unwrap();
        assert_eq!(
            all.iter().map(|m| m.role).collect::<Vec<_>>(),
            [Role::User, Role::Assistant]
        );
        assert!(h.update_message(9999, &MessageUpdate::default()).is_err());
    }

    #[test]
    fn list_paginates_newest_first() {
        let dir = TempDir::new("list");
        let h = dir.open();
        let ids: Vec<i64> = (0..5)
            .map(|i| conversation_with(&h, &format!("T{i}"), "frage", &format!("antwort {i}")))
            .collect();
        // Same-millisecond timestamps are likely here; the id breaks the tie.
        let first = h.list(None, 2).unwrap();
        assert_eq!(
            first
                .items
                .iter()
                .map(|s| s.conversation.id)
                .collect::<Vec<_>>(),
            [ids[4], ids[3]]
        );
        assert_eq!(first.items[0].message_count, 2);
        assert_eq!(first.items[0].preview, "antwort 4");
        let second = h.list(first.next, 2).unwrap();
        assert_eq!(
            second
                .items
                .iter()
                .map(|s| s.conversation.id)
                .collect::<Vec<_>>(),
            [ids[2], ids[1]]
        );
        let third = h.list(second.next, 2).unwrap();
        assert_eq!(
            third
                .items
                .iter()
                .map(|s| s.conversation.id)
                .collect::<Vec<_>>(),
            [ids[0]]
        );
        assert!(third.next.is_none());
    }

    #[test]
    fn full_text_search_finds_words_and_titles() {
        let dir = TempDir::new("search");
        let h = dir.open();
        let rechnung = conversation_with(
            &h,
            "Steuer",
            "Was steht auf der Rechnung?",
            "Die Größe der Rechnung beträgt 42 Euro.",
        );
        let wetter = conversation_with(&h, "Wetter morgen", "Regnet es?", "Ja, ab mittags.");

        let hits = h.search("rechn", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].conversation.id, rechnung);
        assert!(
            hits[0].snippet.contains(MARK_START),
            "{:?}",
            hits[0].snippet
        );

        // Accent-insensitive and multi-word (AND).
        assert_eq!(
            h.search("betragt euro", 10).unwrap()[0].conversation.id,
            rechnung
        );
        assert!(h.search("rechnung regnet", 10).unwrap().is_empty());

        // Title-only match.
        let hits = h.search("wetter", 10).unwrap();
        assert_eq!(
            (hits[0].conversation.id, hits[0].message_id),
            (wetter, None)
        );

        // FTS syntax in user input is literal, not an error.
        assert!(h.search("\"AND -* (", 10).unwrap().is_empty());
        assert!(h.search("   ", 10).unwrap().is_empty());

        // The index follows updates and deletes.
        let msgs = h.messages(wetter).unwrap();
        h.update_message(
            msgs[1].id,
            &MessageUpdate {
                content: Some("Sonnenschein"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            h.search("sonnensch", 10).unwrap()[0].conversation.id,
            wetter
        );
        assert!(h.search("mittags", 10).unwrap().is_empty());
        h.delete_conversation(rechnung).unwrap();
        assert!(h.search("rechnung", 10).unwrap().is_empty());
        h.conn
            .execute(
                "INSERT INTO messages_fts (messages_fts) VALUES ('integrity-check')",
                [],
            )
            .unwrap();
    }

    #[test]
    fn like_fallback_search_works() {
        let dir = TempDir::new("like");
        let mut h = dir.open();
        let id = conversation_with(&h, "x", "Hallo", "Die 100% sichere Antwort");
        h.fts = false;
        let hits = h.search("100%", 10).unwrap();
        assert_eq!(hits[0].conversation.id, id);
        assert_eq!(
            hits[0].snippet,
            format!("Die {MARK_START}100%{MARK_END} sichere Antwort")
        );
        assert!(
            h.search("10_", 10).unwrap().is_empty(),
            "underscore must not be a wildcard"
        );
    }

    #[test]
    fn attachments_are_files_and_go_away_with_their_conversation() {
        let dir = TempDir::new("attach");
        let h = dir.open();
        let conv = conversation_with(&h, "Bild", "Was ist das?", "Ein Hund.");
        let shot = h
            .add_attachment(
                conv,
                None,
                AttachmentKind::Screenshot,
                "image/png",
                b"\x89PNG fake",
            )
            .unwrap();
        let text = h
            .add_attachment(
                conv,
                Some(1),
                AttachmentKind::OcrText,
                "text/plain",
                "Hund".as_bytes(),
            )
            .unwrap();
        assert!(shot.path.ends_with(".png") && text.path.ends_with(".txt"));
        assert!(!Path::new(&shot.path).is_absolute());
        assert_eq!(
            files::read(h.attachment_path(&shot.path).unwrap()).unwrap(),
            b"\x89PNG fake"
        );
        assert_eq!(
            h.attachments(conv).unwrap(),
            vec![shot.clone(), text.clone()]
        );

        assert!(h.delete_conversation(conv).unwrap());
        assert!(gone(h.attachment_path(&shot.path).unwrap()));
        assert!(gone(h.attachment_path(&text.path).unwrap()));
        assert!(gone(dir.path().join("attachments").join(conv.to_string())));
        assert!(h.attachments(conv).unwrap().is_empty());
        assert!(h.messages(conv).unwrap().is_empty());
        assert!(!h.delete_conversation(conv).unwrap());
    }

    #[test]
    fn retention_purges_old_conversations_and_files() {
        let dir = TempDir::new("purge");
        let h = dir.open();
        let old = conversation_with(&h, "alt", "a", "b");
        let fresh = conversation_with(&h, "neu", "c", "d");
        let file = h
            .add_attachment(old, None, AttachmentKind::Crop, "image/png", b"x")
            .unwrap();
        let long_ago = now_ms() - 40 * 86_400_000;
        h.conn
            .execute(
                "UPDATE conversations SET updated_at = ?2 WHERE id = ?1",
                params![old, long_ago],
            )
            .unwrap();

        assert_eq!(h.purge_older_than(0).unwrap(), 0, "0 means keep forever");
        assert_eq!(h.purge_older_than(30).unwrap(), 1);
        assert!(h.conversation(old).unwrap().is_none());
        assert!(h.conversation(fresh).unwrap().is_some());
        assert!(gone(h.attachment_path(&file.path).unwrap()));
    }

    #[test]
    fn exports_markdown() {
        let dir = TempDir::new("export");
        let h = dir.open();
        let conv = h
            .create_conversation(
                Source::Circle,
                "Pflanze bestimmen",
                Some("deepseek/deepseek-v4.1-flash"),
            )
            .unwrap();
        h.append_message(conv, &NewMessage::new(Role::System, "geheim"))
            .unwrap();
        h.append_message(
            conv,
            &NewMessage::new(Role::User, "Welche Pflanze ist das?"),
        )
        .unwrap();
        let a = h
            .append_message(conv, &NewMessage::streaming(None))
            .unwrap();
        h.update_message(
            a,
            &MessageUpdate {
                content: Some("Eine **Monstera**."),
                status: Some(MessageStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
        h.add_attachment(conv, None, AttachmentKind::Crop, "image/png", &[0u8; 2048])
            .unwrap();

        let md = h.export_markdown(conv).unwrap();
        assert!(
            md.starts_with("# Pflanze bestimmen\n\n*Bildschirmsuche · "),
            "{md}"
        );
        assert!(md.contains("`deepseek/deepseek-v4.1-flash`"));
        assert!(md.contains("## Du\n\nWelche Pflanze ist das?\n"));
        assert!(md.contains("## Assistent\n\nEine **Monstera**.\n"));
        assert!(md.contains("*Anhänge: Ausschnitt (2 KB)*"));
        assert!(!md.contains("geheim"), "system prompts are not exported");
        assert!(h.export_markdown(9999).is_err());

        let _en = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        let md = h.export_markdown(conv).unwrap();
        assert!(
            md.starts_with("# Pflanze bestimmen\n\n*Screen search · "),
            "{md}"
        );
        assert!(md.contains("## You\n\nWelche Pflanze ist das?\n"));
        assert!(md.contains("## Assistant\n\nEine **Monstera**.\n"));
        assert!(md.contains("*Attachments: Selection (2 KB)*"));
    }

    #[test]
    fn helpers() {
        assert_eq!(
            mark("Hallo Welt", "welt"),
            format!("Hallo {MARK_START}Welt{MARK_END}")
        );
        assert_eq!(excerpt("kurz", "kurz"), "kurz");
        let long = format!("{}Treffer{}", "a".repeat(100), "b".repeat(100));
        let e = excerpt(&long, "treffer");
        assert!(e.starts_with('…') && e.ends_with('…') && e.contains("Treffer"));
        assert_eq!(human_size(10), "10 B");
        assert_eq!(human_size(1500), "2 KB");
        assert_eq!(human_size(3 * 1024 * 1024 / 2), "1,5 MB");
        assert_eq!(like_pattern("50%_a\\"), "%50\\%\\_a\\\\%");
    }
}
