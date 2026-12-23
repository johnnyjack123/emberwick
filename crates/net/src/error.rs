use crate::chat::ApiError;
use crate::provider::{ProviderKind, Service};

/// Everything that can go wrong talking to an LLM service, encoding images
/// or handing an image to Google Lens. `Display` is German because the pill
/// and the overlay show these messages to the user. They never contain the
/// API key: it only ever travels in a request header.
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
    Api { service: Service, status: u16, error: Option<Box<ApiError>>, body: String },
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

    fn api(f: &mut std::fmt::Formatter<'_>, service: &Service, status: u16, detail: &str) -> std::fmt::Result {
        let openrouter = service.kind == ProviderKind::OpenRouter;
        match status {
            401 => write!(f, "{service} hat den API-Schlüssel abgelehnt. Bitte in den Einstellungen prüfen."),
            402 => write!(f, "Das Guthaben bei {service} reicht für diese Anfrage nicht aus."),
            403 if openrouter => write!(f, "Die Anfrage wurde von der Moderation blockiert: {detail}"),
            403 => write!(f, "{service} hat die Anfrage abgelehnt: {detail}"),
            404 if openrouter => write!(
                f,
                "Für dieses Modell gibt es keinen Anbieter, der die Datenschutz-Einstellungen erfüllt: {detail}"
            ),
            404 => write!(f, "{service} kennt dieses Modell oder diese Adresse nicht: {detail}"),
            408 => write!(f, "{service} antwortet nicht (Zeitüberschreitung)."),
            429 => write!(f, "Zu viele Anfragen an {service}. Bitte kurz warten und erneut versuchen."),
            502 | 503 if openrouter => write!(f, "Der Modellanbieter ist gerade nicht erreichbar: {detail}"),
            502 | 503 | 529 => write!(f, "{service} ist gerade überlastet oder nicht erreichbar: {detail}"),
            _ => write!(f, "Fehler von {service} (HTTP {status}): {detail}"),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::MissingApiKey(s) => write!(f, "Es ist kein API-Schlüssel für {s} hinterlegt."),
            Error::Http(s, ureq::Error::Timeout(_)) => write!(f, "{s} antwortet nicht (Zeitüberschreitung)."),
            Error::Http(s, e) => write!(f, "Keine Verbindung zu {s}: {e}"),
            Error::Io(e) => write!(f, "Ein-/Ausgabefehler: {e}"),
            Error::Json(e) => write!(f, "Der KI-Dienst hat eine unerwartete Antwort geschickt: {e}"),
            Error::Api { service, status, error, body } => Error::api(f, service, *status, &Error::detail(error, body)),
            Error::Provider(e) if e.kind.as_deref() == Some("refusal") => f.write_str(&e.message),
            Error::Provider(e) => write!(f, "Der Modellanbieter hat die Antwort mit einem Fehler beendet: {}", e.message),
            Error::Interrupted => f.write_str("Die Verbindung wurde unterbrochen, die Antwort ist unvollständig."),
            Error::Timeout(s) => write!(f, "{s} antwortet nicht mehr (Zeitüberschreitung)."),
            Error::Broken(s, e) => write!(f, "Die Verbindung zu {s} ist abgebrochen: {e}"),
            Error::Win(e) => write!(f, "Windows-Fehler: {e}"),
            Error::InvalidImage(e) => write!(f, "Das Bild kann nicht verarbeitet werden: {e}"),
            Error::NoBrowser(e) => write!(f, "Der Browser konnte nicht geöffnet werden: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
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
