use crate::chat::ApiError;

#[derive(Debug)]
pub enum Error {
    MissingApiKey,
    Http(ureq::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
    /// Non-2xx answer before any streaming started.
    Api { status: u16, error: Option<ApiError>, body: String },
    Win(windows::core::Error),
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::MissingApiKey => f.write_str("OPENROUTER_API_KEY is not set"),
            Error::Http(e) => write!(f, "HTTP: {e}"),
            Error::Io(e) => write!(f, "I/O: {e}"),
            Error::Json(e) => write!(f, "JSON: {e}"),
            Error::Api { status, error: Some(e), .. } => write!(f, "HTTP {status}: {e}"),
            Error::Api { status, error: None, body } => write!(f, "HTTP {status}: {body}"),
            Error::Win(e) => write!(f, "Windows: {e}"),
            Error::Other(s) => f.write_str(s),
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
