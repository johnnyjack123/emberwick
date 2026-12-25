use emberwick_core::tr;

use crate::chat::ApiError;
use crate::provider::{ProviderKind, Service};

/// Everything that can go wrong talking to an LLM service, encoding images
/// or handing an image to Google Lens. `Display` is in the UI language because
/// the pill and the overlay show these messages to the user. They never contain
/// the API key: it only ever travels in a request header.
#[derive(Debug)]
pub enum Error {
    MissingApiKey(Service),
    /// Connecting, TLS or reading the response failed before streaming.
    Http(Service, ureq::Error),
    Io(std::io::Error),
    /// An answer that is not the JSON the service documents.
    Json(serde_json::Error),
    /// Non-2xx answer before any streaming started. Boxed: errors travel in
    /// every `Result` here and should stay small.
    Api {
        service: Service,
        status: u16,
        error: Option<Box<ApiError>>,
        body: String,
    },
    /// The provider reported an error after streaming had begun.
    Provider(ApiError),
    /// The connection closed before the answer was complete.
    Interrupted,
    /// No data, not even keep-alives, within the idle timeout.
    Timeout(Service),
    /// Transport failure in the middle of a stream.
    Broken(Service, String),
    Win(windows::core::Error),
    InvalidImage(String),
    /// No browser could be started for the Lens handoff.
    NoBrowser(String),
    /// A local model server could not be started; the text is for the user.
    LocalServer(String),
    /// The user stopped a command before it finished.
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The service's own message, if there is one.
    fn detail(error: &Option<Box<ApiError>>, body: &str) -> String {
        match error {
            Some(e) if !e.message.is_empty() => e.message.clone(),
            _ => body.chars().take(300).collect(),
        }
    }

    fn api(
        f: &mut std::fmt::Formatter<'_>,
        service: &Service,
        status: u16,
        detail: &str,
    ) -> std::fmt::Result {
        let openrouter = service.kind == ProviderKind::OpenRouter;
        let text = match status {
            401 => tr!(
                "{service} hat den API-Schlüssel abgelehnt. Bitte in den Einstellungen prüfen.",
                "{service} rejected the API key. Please check it in the settings.",
                service = service
            ),
            402 => tr!(
                "Das Guthaben bei {service} reicht für diese Anfrage nicht aus.",
                "Your {service} credit isn't enough for this request.",
                service = service
            ),
            403 if openrouter => tr!(
                "Die Anfrage wurde von der Moderation blockiert: {detail}",
                "The request was blocked by moderation: {detail}",
                detail = detail
            ),
            403 => tr!(
                "{service} hat die Anfrage abgelehnt: {detail}",
                "{service} refused the request: {detail}",
                service = service,
                detail = detail
            ),
            404 if openrouter => tr!(
                "Für dieses Modell gibt es keinen Anbieter, der die Datenschutz-Einstellungen erfüllt: {detail}",
                "No provider for this model meets your privacy settings: {detail}",
                detail = detail
            ),
            404 => tr!(
                "{service} kennt dieses Modell oder diese Adresse nicht: {detail}",
                "{service} doesn't know this model or address: {detail}",
                service = service,
                detail = detail
            ),
            408 => tr!(
                "{service} antwortet nicht (Zeitüberschreitung).",
                "{service} isn't responding (timed out).",
                service = service
            ),
            429 => tr!(
                "Zu viele Anfragen an {service}. Bitte kurz warten und erneut versuchen.",
                "Too many requests to {service}. Wait a moment and try again.",
                service = service
            ),
            502 | 503 if openrouter => tr!(
                "Der Modellanbieter ist gerade nicht erreichbar: {detail}",
                "The model provider can't be reached right now: {detail}",
                detail = detail
            ),
            502 | 503 | 529 => tr!(
                "{service} ist gerade überlastet oder nicht erreichbar: {detail}",
                "{service} is overloaded or can't be reached right now: {detail}",
                service = service,
                detail = detail
            ),
            _ => tr!(
                "Fehler von {service} (HTTP {status}): {detail}",
                "Error from {service} (HTTP {status}): {detail}",
                service = service,
                status = status,
                detail = detail
            ),
        };
        f.write_str(&text)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Error::MissingApiKey(s) => tr!(
                "Es ist kein API-Schlüssel für {s} hinterlegt.",
                "No API key is stored for {s}.",
                s = s
            ),
            Error::Http(s, ureq::Error::Timeout(_)) => tr!(
                "{s} antwortet nicht (Zeitüberschreitung).",
                "{s} isn't responding (timed out).",
                s = s
            ),
            Error::Http(s, e) => tr!(
                "Keine Verbindung zu {s}: {e}",
                "Can't connect to {s}: {e}",
                s = s,
                e = e
            ),
            Error::Io(e) => tr!("Ein-/Ausgabefehler: {e}", "Input/output error: {e}", e = e),
            Error::Json(e) => tr!(
                "Der KI-Dienst hat eine unerwartete Antwort geschickt: {e}",
                "The AI service sent an unexpected response: {e}",
                e = e
            ),
            Error::Api {
                service,
                status,
                error,
                body,
            } => {
                return Error::api(f, service, *status, &Error::detail(error, body));
            }
            Error::Provider(e) if e.kind.as_deref() == Some("refusal") => {
                return f.write_str(&e.message);
            }
            Error::Provider(e) => tr!(
                "Der Modellanbieter hat die Antwort mit einem Fehler beendet: {m}",
                "The model provider ended the answer with an error: {m}",
                m = e.message
            ),
            Error::Interrupted => tr!(
                "Die Verbindung wurde unterbrochen, die Antwort ist unvollständig.",
                "The connection was interrupted, so the answer is incomplete."
            )
            .to_string(),
            Error::Timeout(s) => tr!(
                "{s} antwortet nicht mehr (Zeitüberschreitung).",
                "{s} stopped responding (timed out).",
                s = s
            ),
            Error::Broken(s, e) => tr!(
                "Die Verbindung zu {s} ist abgebrochen: {e}",
                "The connection to {s} dropped: {e}",
                s = s,
                e = e
            ),
            Error::Win(e) => tr!("Windows-Fehler: {e}", "Windows error: {e}", e = e),
            Error::InvalidImage(e) => tr!(
                "Das Bild kann nicht verarbeitet werden: {e}",
                "Can't process the image: {e}",
                e = e
            ),
            Error::LocalServer(e) => e.clone(),
            Error::Cancelled => tr!("Abgebrochen.", "Cancelled.").into(),
            Error::NoBrowser(e) => tr!(
                "Der Browser konnte nicht geöffnet werden: {e}",
                "Couldn't open the browser: {e}",
                e = e
            ),
        };
        f.write_str(&text)
    }
}

impl std::error::Error for Error {}

impl From<emberwick_models::foundry::Error> for Error {
    fn from(e: emberwick_models::foundry::Error) -> Self {
        match e {
            emberwick_models::foundry::Error::Failed(text) => Error::LocalServer(text),
            emberwick_models::foundry::Error::Cancelled => Error::Cancelled,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
impl From<emberwick_core::files::FileError> for Error {
    fn from(e: emberwick_core::files::FileError) -> Self {
        Error::Io(e.into())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}
impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Error::Win(e)
    }
}
