//! Spike: OpenRouter streaming client and Google Lens browser handoff.
//!
//! Library first, so the modules can move into the real app unchanged; the
//! CLI in `main.rs` only wires them together for manual tests.

#[cfg(not(any(feature = "tls-native", feature = "tls-rustls", feature = "tls-rustls-rustcrypto")))]
compile_error!("enable one TLS backend: `tls-native` (default), `tls-rustls` or `tls-rustls-rustcrypto`");

pub mod b64;
pub mod chat;
pub mod client;
pub mod error;
pub mod image;
pub mod lens;
pub mod models;
pub mod sse;
pub mod testimage;
pub mod win;

pub use error::{Error, Result};
