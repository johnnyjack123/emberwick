//! Errors with German messages that the pill can show as they are.

use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechError {
    /// No active capture endpoint.
    NoMicrophone,
    /// Blocked by the Windows privacy settings.
    MicrophoneAccessDenied,
    /// Another app holds the device in exclusive mode.
    MicrophoneInUse,
    /// Unplugged while recording and no other microphone took over.
    MicrophoneDisconnected,
    /// The device delivers a sample format we cannot convert.
    UnsupportedFormat(String),
    /// Any other WASAPI/COM failure; the payload is technical detail.
    Audio(String),
    /// A model file or folder is missing.
    ModelMissing(PathBuf),
    /// onnxruntime.dll could not be loaded.
    RuntimeMissing { path: PathBuf, detail: String },
    /// The engine exists but was not compiled into this build.
    EngineUnavailable(&'static str),
    /// Unknown engine id in the settings.
    UnknownEngine(String),
    /// Inference or model loading failed.
    Engine(String),
    /// The caller stopped the work (e.g. its client went away).
    Cancelled,
}

impl SpeechError {
    pub(crate) fn engine(context: &str, err: impl fmt::Display) -> Self {
        Self::Engine(format!("{context}: {err}"))
    }
}

impl fmt::Display for SpeechError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoMicrophone => {
                f.write_str("Kein Mikrofon gefunden. Bitte ein Mikrofon anschließen oder in den Windows-Soundeinstellungen aktivieren.")
            }
            Self::MicrophoneAccessDenied => f.write_str(
                "Kein Zugriff auf das Mikrofon. Bitte unter Einstellungen › Datenschutz und Sicherheit › Mikrofon \
                 den Zugriff für Desktop-Apps erlauben.",
            ),
            Self::MicrophoneInUse => f.write_str("Das Mikrofon wird gerade exklusiv von einer anderen App verwendet."),
            Self::MicrophoneDisconnected => f.write_str("Das Mikrofon wurde getrennt."),
            Self::UnsupportedFormat(fmt) => write!(f, "Das Audioformat des Mikrofons wird nicht unterstützt ({fmt})."),
            Self::Audio(detail) => write!(f, "Fehler bei der Audioaufnahme ({detail})."),
            Self::ModelMissing(path) => {
                write!(f, "Spracherkennungsmodell nicht gefunden: {}. Bitte in der App herunterladen.", path.display())
            }
            Self::RuntimeMissing { path, detail } => {
                write!(f, "ONNX Runtime konnte nicht geladen werden ({}): {detail}", path.display())
            }
            Self::EngineUnavailable(name) => write!(f, "Die Spracherkennung „{name}“ ist in dieser Version nicht enthalten."),
            Self::UnknownEngine(id) => write!(f, "Unbekannte Spracherkennung „{id}“."),
            Self::Engine(detail) => write!(f, "Fehler in der Spracherkennung: {detail}"),
            Self::Cancelled => f.write_str("Die Spracherkennung wurde abgebrochen."),
        }
    }
}

impl std::error::Error for SpeechError {}

impl From<ort::Error> for SpeechError {
    fn from(e: ort::Error) -> Self {
        Self::Engine(e.to_string())
    }
}

/// Non-fatal conditions: dictation keeps running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechWarning {
    /// Only digital silence so far: muted device or privacy block.
    MicrophoneSilent,
    /// The previous device vanished and capture continued on the new default.
    DeviceSwitched(String),
}

impl fmt::Display for SpeechWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MicrophoneSilent => f.write_str(
                "Das Mikrofon liefert keinen Ton. Ist es stummgeschaltet oder in den Datenschutzeinstellungen gesperrt?",
            ),
            Self::DeviceSwitched(name) => write!(f, "Mikrofon gewechselt: {name}"),
        }
    }
}
