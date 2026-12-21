use std::fmt;
use std::path::PathBuf;

/// Everything that can go wrong in OCR. `Display` is German because the
/// overlay shows these messages to the user; technical details from ONNX
/// Runtime are appended as they are.
#[derive(Debug)]
pub enum OcrError {
    /// `onnxruntime.dll` could not be loaded or initialized.
    Runtime { path: PathBuf, detail: String },
    /// A model file is missing or ONNX Runtime refused it.
    Model { path: PathBuf, detail: String },
    /// The character dictionary of the recognition model is unusable.
    Dictionary { path: PathBuf, detail: String },
    /// Pixel buffer and declared size/stride do not match.
    InvalidImage(String),
    /// Inference failed or produced output of an unexpected shape.
    Inference(String),
    /// The caller cancelled the work.
    Cancelled,
}

impl fmt::Display for OcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OcrError::Runtime { path, detail } => {
                write!(f, "ONNX Runtime konnte nicht geladen werden ({}): {detail}", path.display())
            }
            OcrError::Model { path, detail } => {
                write!(f, "Das OCR-Modell konnte nicht geladen werden ({}): {detail}", path.display())
            }
            OcrError::Dictionary { path, detail } => {
                write!(f, "Die Zeichenliste des OCR-Modells ist ungültig ({}): {detail}", path.display())
            }
            OcrError::InvalidImage(detail) => write!(f, "Ungültiges Bild für die Texterkennung: {detail}"),
            OcrError::Inference(detail) => write!(f, "Die Texterkennung ist fehlgeschlagen: {detail}"),
            OcrError::Cancelled => f.write_str("Die Texterkennung wurde abgebrochen."),
        }
    }
}

impl std::error::Error for OcrError {}

impl From<ort::Error> for OcrError {
    fn from(e: ort::Error) -> Self {
        OcrError::Inference(e.to_string())
    }
}
