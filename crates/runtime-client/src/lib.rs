//! Client of the local AI runtime: OCR, speech recognition, embeddings and semantic
//! search for other programs, over a named pipe that only the current user can open.
//!
//! [`Client::connect`] starts the runtime if it is not running (it exits again
//! when idle), so callers need nothing else installed or running beforehand.
//!
//! ```no_run
//! use emberwick_runtime_client::Client;
//! use serde_json::json;
//!
//! let mut client = Client::connect()?;
//! client.hello("mein-skript")?;
//! let result = client.call("ocr.recognize", json!({ "image": { "path": r"C:\scan.png" } }))?;
//! println!("{}", result["text"]);
//! # Ok::<(), emberwick_runtime_client::Error>(())
//! ```
//!
//! [`protocol`] holds what the runtime itself shares with its clients: framing,
//! error codes, method names. The protocol is described in `docs/runtime-api.md`.
//! [`consent`] is the flow of the runtime manager's consent dialog, [`overrides`] the
//! development variables an installed runtime or manager ignores.

mod client;
pub mod consent;
pub mod overrides;
pub mod protocol;
pub mod wakeword;
mod start;

pub use client::{Client, Error, Notification};
pub use start::{
    manager_exe, registered_path, runtime_exe, spawn_manager, spawn_program, start_runtime,
    start_runtime_at,
};
