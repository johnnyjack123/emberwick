use std::fmt;
use std::path::PathBuf;

use pilotlight_core::tr;

/// Everything that can go wrong in OCR. `Display` is in the UI language because
/// the overlay shows these messages to the user; technical details from ONNX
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
        let text = match self {
            OcrError::Runtime { path, detail } => tr!(
                "ONNX Runtime konnte nicht geladen werden ({path}): {detail}",
                "Couldn't load ONNX Runtime ({path}): {detail}",
                path = path.display(),
                detail = detail
            ),
            OcrError::Model { path, detail } => tr!(
                "Das OCR-Modell konnte nicht geladen werden ({path}): {detail}",
                "Couldn't load the OCR model ({path}): {detail}",
                path = path.display(),
                detail = detail
            ),
            OcrError::Dictionary { path, detail } => tr!(
                "Die Zeichenliste des OCR-Modells ist ungültig ({path}): {detail}",
                "The character list of the OCR model is invalid ({path}): {detail}",
                path = path.display(),
                detail = detail
            ),
            OcrError::InvalidImage(detail) => tr!(
                "Ungültiges Bild für die Texterkennung: {detail}",
                "Invalid image for text recognition: {detail}",
                detail = detail
            ),
            OcrError::Inference(detail) => tr!(
                "Die Texterkennung ist fehlgeschlagen: {detail}",
                "Text recognition failed: {detail}",
                detail = detail
            ),
            OcrError::Cancelled => tr!(
                "Die Texterkennung wurde abgebrochen.",
                "Text recognition was cancelled."
            )
            .into(),
        };
        f.write_str(&text)
    }
}

impl std::error::Error for OcrError {}

impl From<ort::Error> for OcrError {
    fn from(e: ort::Error) -> Self {
        OcrError::Inference(e.to_string())
    }
}
