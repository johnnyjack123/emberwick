use crate::chat::ApiError;

/// Everything that can go wrong talking to OpenRouter, encoding images or
/// handing an image to Google Lens. `Display` is German because the pill and
/// the overlay show these messages to the user. They never contain the API
/// key: it only ever travels in a request header.
#[derive(Debug)]
pub enum Error {
    MissingApiKey,
    /// Connecting, TLS or reading the response failed before streaming.
    Http(ureq::Error),
    Io(std::io::Error),
    /// An answer that is not the JSON OpenRouter documents.
    Json(serde_json::Error),
    /// Non-2xx answer before any streaming started.
    Api { status: u16, error: Option<ApiError>, body: String },
    /// The provider reported an error after streaming had begun.
    Provider(ApiError),
    /// The connection closed before the answer was complete.
    Interrupted,
    /// No data, not even keep-alives, within the idle timeout.
    Timeout,
    /// Transport failure in the middle of a stream.
    Broken(String),
    Win(windows::core::Error),
    InvalidImage(String),
    /// No browser could be started for the Lens handoff.
    NoBrowser(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The provider's or OpenRouter's own message, if there is one.
    fn detail(error: &Option<ApiError>, body: &str) -> String {
        match error {
            Some(e) if !e.message.is_empty() => e.message.clone(),
            _ => body.chars().take(300).collect(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::MissingApiKey => f.write_str("Es ist kein OpenRouter-API-Schlüssel hinterlegt."),
            Error::Http(ureq::Error::Timeout(_)) => f.write_str("OpenRouter antwortet nicht (Zeitüberschreitung)."),
            Error::Http(e) => write!(f, "Keine Verbindung zu OpenRouter: {e}"),
            Error::Io(e) => write!(f, "Ein-/Ausgabefehler: {e}"),
            Error::Json(e) => write!(f, "OpenRouter hat eine unerwartete Antwort geschickt: {e}"),
            Error::Api { status, error, body } => {
                let detail = Error::detail(error, body);
                match status {
                    401 => f.write_str("OpenRouter hat den API-Schlüssel abgelehnt. Bitte in den Einstellungen prüfen."),
                    402 => f.write_str("Das OpenRouter-Guthaben reicht für diese Anfrage nicht aus."),
                    403 => write!(f, "Die Anfrage wurde von der Moderation blockiert: {detail}"),
                    404 => write!(
                        f,
                        "Für dieses Modell gibt es keinen Anbieter, der die Datenschutz-Einstellungen erfüllt: {detail}"
                    ),
                    408 => f.write_str("OpenRouter antwortet nicht (Zeitüberschreitung)."),
                    429 => f.write_str("Zu viele Anfragen. Bitte kurz warten und erneut versuchen."),
                    502 | 503 => write!(f, "Der Modellanbieter ist gerade nicht erreichbar: {detail}"),
                    _ => write!(f, "OpenRouter-Fehler (HTTP {status}): {detail}"),
                }
            }
            Error::Provider(e) => write!(f, "Der Modellanbieter hat die Antwort mit einem Fehler beendet: {}", e.message),
            Error::Interrupted => f.write_str("Die Verbindung wurde unterbrochen, die Antwort ist unvollständig."),
            Error::Timeout => f.write_str("OpenRouter antwortet nicht mehr (Zeitüberschreitung)."),
            Error::Broken(e) => write!(f, "Die Verbindung zu OpenRouter ist abgebrochen: {e}"),
            Error::Win(e) => write!(f, "Windows-Fehler: {e}"),
            Error::InvalidImage(e) => write!(f, "Das Bild kann nicht verarbeitet werden: {e}"),
            Error::NoBrowser(e) => write!(f, "Der Browser konnte nicht geöffnet werden: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Self {
        Error::Http(e)
    }
}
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
