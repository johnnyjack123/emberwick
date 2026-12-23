//! Conversation history (SQLite) and secrets (Windows Credential Manager).
//!
//! Used by the worker processes and the client app, never by the idle daemon.

pub mod history;
pub mod meta;
pub mod secrets;

use std::fmt;

pub use history::{
    Attachment, AttachmentKind, Conversation, ConversationSummary, Cursor, History, Message,
    MessageStatus, MessageUpdate, NewMessage, Page, Role, SearchHit, Source, Usage,
};
pub use meta::{AnswerMeta, CostSource, Tariff, TariffSource};

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// A Windows API call failed.
    Windows(windows::core::Error),
    /// The database was written by a newer version of the app.
    SchemaTooNew {
        found: u32,
        supported: u32,
    },
    /// Input the store refuses, e.g. an oversized secret.
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "Datenbankfehler: {e}"),
            StoreError::Io(e) => write!(f, "Dateifehler: {e}"),
            StoreError::Windows(e) => write!(f, "Windows-Fehler: {}", e.message()),
            StoreError::SchemaTooNew { found, supported } => write!(
                f,
                "Der Verlauf stammt von einer neueren Version (Schema {found}, unterstützt bis {supported})"
            ),
            StoreError::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Sqlite(e) => Some(e),
            StoreError::Io(e) => Some(e),
            StoreError::Windows(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

impl From<windows::core::Error> for StoreError {
    fn from(e: windows::core::Error) -> Self {
        StoreError::Windows(e)
    }
}
