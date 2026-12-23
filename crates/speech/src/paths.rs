//! Model file layout below the app's `models` folder, plus development
//! defaults for tests and examples. The app passes its own paths in.

use std::path::{Path, PathBuf};

/// Layout of the speech models below a `models` folder:
///
/// ```text
/// models/stt/parakeet-tdt-0.6b-v3-int8/   nemo128.onnx, encoder-model.int8.onnx, decoder_joint-model.int8.onnx, vocab.txt
/// models/stt/silero-vad/silero_vad.onnx
/// models/stt/whisper/ggml-<name>.bin
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPaths {
    pub root: PathBuf,
}

impl ModelPaths {
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: models_dir.into(),
        }
    }

    pub fn parakeet_dir(&self) -> PathBuf {
        self.root.join("stt").join("parakeet-tdt-0.6b-v3-int8")
    }

    pub fn silero_vad(&self) -> PathBuf {
        self.root
            .join("stt")
            .join("silero-vad")
            .join("silero_vad.onnx")
    }

    /// `name` without prefix and extension, e.g. `small-q8_0`.
    pub fn whisper_model(&self, name: &str) -> PathBuf {
        self.root
            .join("stt")
            .join("whisper")
            .join(format!("ggml-{name}.bin"))
    }
}

/// Defaults for tests, examples and development builds.
///
/// `CTS_MODELS_DIR` and `CTS_ORT_DLL` override them. Without overrides the
/// workspace's own `models/` and `third_party/` are used if present, else the
/// main checkout's (a git worktree has neither). Models fall back to where the
/// app keeps them, since the checkout usually has none.
pub mod dev {
    use super::*;

    const MAIN_CHECKOUT: &str = r"C:\Users\jonat\Documents\Programmieren\circle_to_search";
    const ORT_DLL: &str = r"third_party\onnxruntime-win-arm64-1.32.0\lib\onnxruntime.dll";

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
    }

    fn first_existing(candidates: [PathBuf; 2]) -> PathBuf {
        let [own, main] = candidates;
        if own.exists() { own } else { main }
    }

    pub fn models_dir() -> PathBuf {
        if let Some(p) = std::env::var_os("CTS_MODELS_DIR") {
            return PathBuf::from(p);
        }
        [
            workspace_root().join("models"),
            Path::new(MAIN_CHECKOUT).join("models"),
        ]
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap_or_else(cts_core::paths::models_dir)
    }

    pub fn model_paths() -> ModelPaths {
        ModelPaths::new(models_dir())
    }

    pub fn ort_dll() -> PathBuf {
        if let Some(p) = std::env::var_os("CTS_ORT_DLL") {
            return PathBuf::from(p);
        }
        first_existing([
            workspace_root().join(ORT_DLL),
            Path::new(MAIN_CHECKOUT).join(ORT_DLL),
        ])
    }

    /// The spike's test audio (FLEURS de_de and Hedda). Not in the repo.
    pub fn testdata_dir() -> PathBuf {
        let rel = Path::new("spikes").join("stt-bench").join("testdata");
        first_existing([
            workspace_root().join(&rel),
            Path::new(MAIN_CHECKOUT).join(rel),
        ])
    }
}
