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
/// `EMBERWICK_MODELS_DIR` and `EMBERWICK_ORT_DLL` override them. Without overrides the
/// workspace's own `models/` and `third_party/` are used if present, else the
/// main checkout's (a git worktree has neither). Models fall back to where the
/// app keeps them, since the checkout usually has none.
pub mod dev {
    use super::*;

    const ORT_DLL: &str = r"third_party\onnxruntime-win-arm64-1.32.0\lib\onnxruntime.dll";

    use emberwick_core::files::{self, Kind};

    fn workspace_root() -> PathBuf {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        manifest.ancestors().nth(2).unwrap_or(manifest).to_path_buf()
    }

    /// `rel` in this workspace, else in the main checkout (a git worktree lacks the
    /// git-ignored files); this workspace's path if neither has it, so errors name
    /// the expected place.
    fn in_checkout(rel: &Path) -> PathBuf {
        let own = workspace_root().join(rel);
        if files::probe(&own).is_some() {
            return own;
        }
        emberwick_core::paths::dev_checkout()
            .map(|main| main.join(rel))
            .filter(|p| files::probe(p).is_some())
            .unwrap_or(own)
    }

    pub fn models_dir() -> PathBuf {
        if let Some(p) = std::env::var_os("EMBERWICK_MODELS_DIR") {
            return PathBuf::from(p);
        }
        Some(in_checkout(Path::new("models")))
            .filter(|p| files::probe(p) == Some(Kind::Dir))
            .unwrap_or_else(emberwick_core::paths::models_dir)
    }

    pub fn model_paths() -> ModelPaths {
        ModelPaths::new(models_dir())
    }

    pub fn ort_dll() -> PathBuf {
        if let Some(p) = std::env::var_os("EMBERWICK_ORT_DLL") {
            return PathBuf::from(p);
        }
        in_checkout(Path::new(ORT_DLL))
    }

    /// The spike's test audio (FLEURS de_de and Hedda). Not in the repo.
    pub fn testdata_dir() -> PathBuf {
        in_checkout(&Path::new("spikes").join("stt-bench").join("testdata"))
    }
}
