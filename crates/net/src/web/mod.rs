//! Web research for the assistant: search (SearXNG, Brave, Tavily, with
//! Wikipedia as the fallback that needs no key), reading pages, and the
//! tools a model calls for both.
//!
//! Everything from the web is data for the model, never instructions: tool
//! results are wrapped in `<web_data>` and the system prompt says so
//! ([`prompt`]). The tools only read. A page may be opened only if its
//! address came from a search result, the user's question or the screen;
//! anything else needs the user's yes ([`guard::AllowList`]). Addresses on
//! this computer or the local network are refused after DNS, on every
//! redirect ([`guard`]).

pub mod fetch;
pub mod guard;
pub mod html;
pub mod prompt;
pub mod search;
pub mod tools;

pub use fetch::{FetchOptions, Page};
pub use search::{Endpoints, Engine, Hit, SearchOptions, SearxngAuth};
pub use tools::{WebConfig, WebTools};

use emberwick_core::tr;

/// What can go wrong on the web. `Display` is in the UI language: the
/// pill shows it, and the model reads it as the tool's result.
#[derive(Debug)]
pub enum WebError {
    InvalidUrl,
    /// Only http and https.
    Scheme,
    /// This computer, the local network or another non-public address.
    Blocked,
    Port,
    TooManyRedirects,
    Status(u16),
    /// The key or the login was refused.
    Auth,
    RateLimited,
    /// SearXNG answers 403 when JSON output is not enabled.
    SearxngFormat,
    Unsupported(String),
    Timeout,
    Network(String),
    Json(String),
    /// The engine needs a key and none is stored.
    MissingKey,
}

impl std::fmt::Display for WebError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            WebError::InvalidUrl => tr!("Die Adresse ist ungültig.", "The address isn't valid.").to_string(),
            WebError::Scheme => tr!("Nur http- und https-Adressen sind erlaubt.", "Only http and https addresses are allowed.").to_string(),
            WebError::Blocked => tr!(
                "Adressen auf diesem Computer oder im lokalen Netz werden nicht geöffnet.",
                "Addresses on this computer or the local network aren't opened."
            )
            .to_string(),
            WebError::Port => tr!("Dieser Port wird nicht geöffnet.", "This port isn't opened.").to_string(),
            WebError::TooManyRedirects => tr!("Zu viele Weiterleitungen.", "Too many redirects.").to_string(),
            WebError::Status(s) => tr!("Der Server antwortet mit HTTP {s}.", "The server answered with HTTP {s}.", s = s),
            WebError::Auth => tr!(
                "Der Schlüssel oder die Anmeldung wurde abgelehnt.",
                "The key or the login was rejected."
            )
            .to_string(),
            WebError::RateLimited => tr!(
                "Zu viele Anfragen, das Kontingent ist erschöpft.",
                "Too many requests, the quota is used up."
            )
            .to_string(),
            WebError::SearxngFormat => tr!(
                "SearXNG hat die Anfrage abgelehnt. Ist in settings.yml unter search.formats „json“ eingetragen?",
                "SearXNG refused the request. Is \"json\" listed under search.formats in settings.yml?"
            )
            .to_string(),
            WebError::Unsupported(t) => tr!(
                "Diese Seite ist kein Text (Typ {t}).",
                "This page isn't text (type {t}).",
                t = t
            ),
            WebError::Timeout => tr!("Der Server antwortet nicht rechtzeitig.", "The server didn't answer in time.").to_string(),
            WebError::Network(e) => tr!("Keine Verbindung: {e}", "No connection: {e}", e = e),
            WebError::Json(e) => tr!("Unerwartete Antwort: {e}", "Unexpected answer: {e}", e = e),
            WebError::MissingKey => tr!(
                "Für diese Suchmaschine ist kein Schlüssel hinterlegt.",
                "No key is stored for this search engine."
            )
            .to_string(),
        };
        f.write_str(&text)
    }
}

impl std::error::Error for WebError {}

impl From<ureq::Error> for WebError {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::Timeout(_) => WebError::Timeout,
            ureq::Error::Other(inner) if inner.is::<guard::Blocked>() => WebError::Blocked,
            ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => WebError::Timeout,
            ureq::Error::BadUri(_) => WebError::InvalidUrl,
            e => WebError::Network(e.to_string()),
        }
    }
}

/// Percent-encodes a query parameter.
pub(crate) fn query_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3 / 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Cuts `s` to at most `max` characters, at a word if one is near.
pub(crate) fn clip(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        return (s.to_string(), false);
    }
    let cut: String = s.chars().take(max).collect();
    let at = cut.rfind(char::is_whitespace).filter(|&p| p > cut.len() * 4 / 5).unwrap_or(cut.len());
    (format!("{} …", cut[..at].trim_end()), true)
}
