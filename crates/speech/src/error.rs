//! Errors with messages in the UI language that the pill can show as they are.

use std::fmt;
use std::path::PathBuf;

use emberwick_core::tr;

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
        let text = match self {
            Self::NoMicrophone => tr!(
                "Kein Mikrofon gefunden. Bitte ein Mikrofon anschließen oder in den Windows-Soundeinstellungen aktivieren.",
                "No microphone found. Please connect one or turn it on in the Windows sound settings."
            )
            .into(),
            Self::MicrophoneAccessDenied => tr!(
                "Kein Zugriff auf das Mikrofon. Bitte unter Einstellungen › Datenschutz und Sicherheit › Mikrofon den Zugriff für Desktop-Apps erlauben.",
                "No access to the microphone. Please allow desktop apps to use it under Settings › Privacy & security › Microphone."
            )
            .into(),
            Self::MicrophoneInUse => tr!(
                "Das Mikrofon wird gerade exklusiv von einer anderen App verwendet.",
                "Another app is using the microphone exclusively right now."
            )
            .into(),
            Self::MicrophoneDisconnected => tr!("Das Mikrofon wurde getrennt.", "The microphone was disconnected.").into(),
            Self::UnsupportedFormat(fmt) => tr!(
                "Das Audioformat des Mikrofons wird nicht unterstützt ({fmt}).",
                "The microphone's audio format isn't supported ({fmt}).",
                fmt = fmt
            ),
            Self::Audio(detail) => tr!(
                "Fehler bei der Audioaufnahme ({detail}).",
                "Audio recording failed ({detail}).",
                detail = detail
            ),
            Self::ModelMissing(path) => tr!(
                "Spracherkennungsmodell nicht gefunden: {path}. Bitte in {runtime} unter „Modelle“ herunterladen.",
                "Speech recognition model not found: {path}. Please download it in {runtime} under \"Models\".",
                path = path.display(),
                runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
            ),
            Self::RuntimeMissing { path, detail } => tr!(
                "ONNX Runtime konnte nicht geladen werden ({path}): {detail}",
                "Couldn't load ONNX Runtime ({path}): {detail}",
                path = path.display(),
                detail = detail
            ),
            Self::EngineUnavailable(name) => tr!(
                "Die Spracherkennung „{name}“ ist in dieser Version nicht enthalten.",
                "The speech recognition \"{name}\" isn't included in this version.",
                name = name
            ),
            Self::UnknownEngine(id) => tr!(
                "Unbekannte Spracherkennung „{id}“.",
                "Unknown speech recognition \"{id}\".",
                id = id
            ),
            Self::Engine(detail) => tr!(
                "Fehler in der Spracherkennung: {detail}",
                "Speech recognition error: {detail}",
                detail = detail
            ),
            Self::Cancelled => tr!("Die Spracherkennung wurde abgebrochen.", "Speech recognition was cancelled.").into(),
        };
        f.write_str(&text)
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
            Self::MicrophoneSilent => f.write_str(tr!(
                "Das Mikrofon liefert keinen Ton. Ist es stummgeschaltet oder in den Datenschutzeinstellungen gesperrt?",
                "The microphone isn't picking up any sound. Is it muted or blocked in the privacy settings?"
            )),
            Self::DeviceSwitched(name) => f.write_str(&tr!(
                "Mikrofon gewechselt: {name}",
                "Switched microphone: {name}",
                name = name
            )),
        }
    }
}
