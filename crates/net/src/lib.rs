//! LLM client (OpenRouter, Chat Completions endpoints, Anthropic), Google
//! Lens handoff and image encoding for uploads.
//!
//! Everything is blocking and runtime-free: the assistant and Circle workers
//! are short-lived processes, and a background thread per request costs far
//! less RAM than an async runtime.
//!
//! Streaming a chat answer from a worker:
//!
//! ```no_run
//! use emberwick_net::{ApiKey, ChatEvent, ChatRequest, ChatSession, Client, ClientConfig, Message};
//!
//! # fn demo(key_from_credential_store: String) {
//! let key = ApiKey::new(key_from_credential_store).expect("Schlüssel fehlt");
//! let client = Client::new(ClientConfig::with_key(key));
//! let mut request = ChatRequest::new("deepseek/deepseek-v4.1-flash");
//! request.messages.push(Message::user("Was ist eine Zündflamme?"));
//! let session = ChatSession::start(&client, request, None);
//! // On the UI thread, e.g. per frame or after the waker fired:
//! while let Some(event) = session.try_recv() {
//!     match event {
//!         ChatEvent::Content(delta) => print!("{delta}"),
//!         ChatEvent::Error(e) => eprintln!("{e}"),
//!         ChatEvent::Done(_) => break,
//!         _ => {}
//!     }
//! }
//! # }
//! ```

pub mod anthropic;
mod b64;
pub mod chat;
pub mod client;
pub mod error;
pub mod foundry;
pub mod image;
pub mod lens;
#[cfg(test)]
mod mock;
pub mod models;
pub mod provider;
mod session;
pub mod sse;
mod textcall;
pub mod web;
mod win;

pub use chat::{
    ChatRequest, Message, ProviderPrefs, ReasoningOpts, Role, StreamEnd, StreamSummary, ToolCall, ToolSpec, Usage,
};
pub use client::{ApiKey, Attribution, CancelToken, Client, ClientConfig};
pub use error::{Error, Result};
pub use image::{EncodedImage, ImageLimits};
pub use lens::{Handoff, LensMode, LensOptions};
pub use models::{Model, ModelCatalog};
pub use provider::{ProviderKind, Service};
pub use session::{
    ChatEvent, ChatSession, MAX_TOOL_ROUNDS, Prepare, Prepared, Progress, SessionOptions, Source, ToolMode, Tools, Waker, append_system,
    parse_text_call,
};
