//! Conversation history (SQLite) and secrets (Windows Credential Manager).
//!
//! Used by the worker processes and the client app, never by the idle daemon.

pub mod history;
pub mod meta;
pub mod secrets;

use std::fmt;

use emberwick_core::tr;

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
            StoreError::Sqlite(e) => f.write_str(&tr!("Datenbankfehler: {e}", "Database error: {e}", e = e)),
            StoreError::Io(e) => f.write_str(&tr!("Dateifehler: {e}", "File error: {e}", e = e)),
            StoreError::Windows(e) => f.write_str(&tr!("Windows-Fehler: {e}", "Windows error: {e}", e = e.message())),
            StoreError::SchemaTooNew { found, supported } => f.write_str(&tr!(
                "Der Verlauf stammt von einer neueren Version (Schema {found}, unterstützt bis {supported})",
                "The history comes from a newer version (schema {found}, supported up to {supported})",
                found = found,
                supported = supported
            )),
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

impl From<emberwick_core::files::FileError> for StoreError {
    fn from(e: emberwick_core::files::FileError) -> Self {
        StoreError::Io(e.into())
    }
}

impl From<windows::core::Error> for StoreError {
    fn from(e: windows::core::Error) -> Self {
        StoreError::Windows(e)
    }
}
