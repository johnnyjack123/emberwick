//! The local models the OCR, speech, embedding and photo search engines need: where they come
//! from, whether they are present, verification and download. Shared by the client app, the
//! installer and the local AI runtime (whose [`modules`] own these packages), so
//! all of them agree on the same pinned files.
//!
//! Sources are pinned to a commit, and every file has its size and SHA-256, checked
//! against the upstream metadata (Hugging Face LFS ids, GitHub blob ids) on
//! 2026-12-22. A moved or replaced upstream file therefore fails verification
//! instead of silently loading something else. Files we made ourselves (the photo search's
//! text tower, the local voices) are release assets of this repository, checked by
//! downloading them again on 2026-12-24. Packages not uploaded yet
//! ([`Package::published`] false) are built
//! locally and checked against the same table, but never downloaded.

pub mod download;
pub mod foundry;
pub mod http;
pub mod modules;
pub mod groups;
pub mod need;
pub mod remove;

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::HSTRING;

use emberwick_core::config::{Config, EmbedModelKind, OcrEngineKind, SpeechEngineKind};
use emberwick_core::i18n::Text;
use emberwick_core::files;
use emberwick_core::tr;

pub struct ModelFile {
    /// Relative to the models folder, with forward slashes.
    pub rel: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    base: &'static str,
    remote: &'static str,
}

impl ModelFile {
    pub fn url(&self) -> String {
        format!("{}/{}", self.base, self.remote)
    }

    pub fn path(&self, models_dir: &Path) -> PathBuf {
        files::safe_join(models_dir, self.rel)
            .expect("package_table_is_consistent checks every name")
    }
}

pub struct Package {
    pub id: &'static str,
    pub name: Text,
    pub purpose: Text,
    pub glyph: &'static str,
    /// Folder of the package, relative to the models folder.
    pub folder: &'static str,
    pub source: Text,
    pub source_url: &'static str,
    pub license: &'static str,
    /// Terms beyond an open-source licence that the user accepts by downloading; shown
    /// next to every download of the package.
    pub terms: Option<Terms>,
    /// Which languages it handles, for the runtime's language choice.
    pub languages: Languages,
    /// Whether the files are online at their URLs. Self-made packages are listed before
    /// their release is published; they can be checked and used, not downloaded.
    pub published: bool,
    /// Packages it can't work without (the audio decoder all voices share, the voice
    /// activity detector). [`download()`] fetches them first; [`removal_plan`] keeps them
    /// while another package on disk still needs them.
    pub requires: &'static [&'static str],
    pub files: &'static [ModelFile],
    pub in_use: fn(&Config) -> bool,
}

/// The languages a model handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Languages {
    /// Language plays no role (detects or compares sounds, decodes audio).
    Independent,
    /// Exactly these (ISO 639-1).
    Only(&'static [&'static str]),
    /// About a hundred, German and English among them.
    Many,
    /// Text in Latin script (most European languages).
    Latin,
}

impl Languages {
    /// Whether it handles language `code` (ISO 639-1).
    pub fn covers(self, code: &str) -> bool {
        match self {
            Languages::Independent | Languages::Many => true,
            Languages::Only(list) => list.iter().any(|c| c.eq_ignore_ascii_case(code)),
            // Only German and English are offered, both in Latin script.
            Languages::Latin => matches!(code, "de" | "en"),
        }
    }

    /// For the user: "Deutsch", "25 europäische Sprachen", "lateinische Schrift" …
    pub fn describe(self) -> String {
        match self {
            Languages::Independent => tr!("unabhängig von der Sprache", "any language").into(),
            Languages::Many => tr!("etwa 100 Sprachen", "about 100 languages").into(),
            Languages::Latin => tr!("Text in lateinischer Schrift", "text in Latin script").into(),
            Languages::Only(list) if list.len() > 3 => tr!(
                "{n} europäische Sprachen",
                "{n} European languages",
                n = list.len()
            ),
            Languages::Only(list) => list
                .iter()
                .map(|c| language_name(c))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }
}

/// The name of a language the app offers, in the UI language.
pub fn language_name(code: &str) -> String {
    match code {
        "de" => tr!("Deutsch", "German").into(),
        "en" => tr!("Englisch", "English").into(),
        other => other.to_string(),
    }
}

/// The 25 languages of Parakeet TDT 0.6B v3 (model card).
const PARAKEET_LANGUAGES: &[&str] = &[
    "bg", "hr", "cs", "da", "nl", "en", "et", "fi", "fr", "de", "el", "hu", "it", "lv", "lt",
    "mt", "pl", "pt", "ro", "sk", "sl", "es", "sv", "ru", "uk",
];

/// Pocket TTS voices, a package per language, so only the chosen languages are loaded.
pub const TTS_LANGUAGES: &[&str] = &["de", "en"];

/// The package with the voices for `code`.
pub fn tts_package(code: &str) -> Option<&'static Package> {
    match code {
        "de" => Package::by_id("tts-pocket-de"),
        "en" => Package::by_id("tts-pocket-en"),
        _ => None,
    }
}

/// A licence the user should read before downloading, with where to read it.
pub struct Terms {
    pub note: Text,
    pub url: &'static str,
}

/// The Gemma Terms of Use cover EmbeddingGemma: use and redistribution are allowed, but
/// the use restrictions (Prohibited Use Policy) travel with the model.
pub const GEMMA_TERMS: Terms = Terms {
    note: Text::new(
        "EmbeddingGemma steht unter den Gemma Terms of Use von Google. Mit dem Herunterladen stimmst du ihnen und der Gemma Prohibited Use Policy zu.",
        "EmbeddingGemma is provided under Google's Gemma Terms of Use. By downloading it you agree to them and to the Gemma Prohibited Use Policy.",
    ),
    url: "https://ai.google.dev/gemma/terms",
};

const HF_DET: &str = "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx/resolve/e6f4fa85f00e168c862bc462aebca69eef9b3d3d";
const HF_REC: &str = "https://huggingface.co/PaddlePaddle/latin_PP-OCRv5_mobile_rec_onnx/resolve/89d3a50e2c27e2e7cceeab0e944c25c807d5db4f";
const HF_PARAKEET: &str = "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/2b137ccbd5ba5421c1e1391a227af0ab94a9beb5";
const HF_WHISPER: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";
const GH_SILERO: &str = "https://raw.githubusercontent.com/snakers4/silero-vad/63d4a2a7bfce8cd9bb39ed8fa0afcb5236d73e01";
const HF_GEMMA: &str = "https://huggingface.co/onnx-community/embeddinggemma-300m-ONNX/resolve/5090578d9565bb06545b4552f76e6bc2c93e4a66";
const HF_E5_ONNX: &str = "https://huggingface.co/Xenova/multilingual-e5-small/resolve/761b726dd34fb83930e26aab4e9ac3899aa1fa78";
// The original tokenizer, against which the spike checked the token ids (Xenova's copy is a
// different file).
const HF_E5: &str = "https://huggingface.co/intfloat/multilingual-e5-small/resolve/614241f622f53c4eeff9890bdc4f31cfecc418b3";
// No commit-pinned copy exists on Hugging Face; the release tag plus the SHA-256 below pin
// the files (release assets of v0.5.1, uploaded 2023-10-09).
const GH_OWW: &str = "https://github.com/dscripka/openWakeWord/releases/download/v0.5.1";
const HF_SIGLIP: &str = "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/dedd1e35000301332db9d8d769b3c0f9d5af72ad";
// Self-made (the token table of the upstream 4-bit text tower as int8), so it is hosted as a
// release asset of this repository; the release notes say how it was made and give its hash.
const GH_SIGLIP: &str = "https://github.com/johnnyjack123/emberwick/releases/download/models-siglip2-b16-224-v1";
// Self-made from Kyutai's Pocket TTS (CC BY 4.0): ONNX exports, int8 flow model, voice states
// in float16; how is in `spikes/pocket-tts/RESULTS.md` and each package's NOTICE.md. One
// release per package, because the language packages share file names. Published on
// 2026-12-24 after the licence review.
const GH_POCKET_MIMI: &str = "https://github.com/johnnyjack123/emberwick/releases/download/models-pocket-tts-mimi-v1";
const GH_POCKET_DE: &str = "https://github.com/johnnyjack123/emberwick/releases/download/models-pocket-tts-de-v1";
const GH_POCKET_EN: &str = "https://github.com/johnnyjack123/emberwick/releases/download/models-pocket-tts-en-v1";
const POCKET_SOURCE: Text = Text::new(
    "Kyutai Pocket TTS (ohne Stimmklonen), umgewandelt in ONNX; Stimmen aus VCTK (CC BY 4.0) und Voice-Zero/LibriVox (CC0)",
    "Kyutai Pocket TTS (without voice cloning), converted to ONNX; voices from VCTK (CC BY 4.0) and Voice-Zero/LibriVox (CC0)",
);

macro_rules! file {
    ($rel:literal, $size:literal, $sha:literal, $base:expr, $remote:literal) => {
        ModelFile {
            rel: $rel,
            size: $size,
            sha256: $sha,
            base: $base,
            remote: $remote,
        }
    };
}

// One line per file keeps the table scannable.
#[rustfmt::skip]
pub static PACKAGES: &[Package] = &[
    Package {
        id: "ocr",
        name: Text::new("Texterkennung (PP-OCRv5 mobile, lateinisch)", "Text recognition (PP-OCRv5 mobile, Latin)"),
        purpose: Text::new(
            "Erkennt Text auf dem Bildschirm für die Bildschirmsuche und den Assistenten.",
            "Recognizes text on the screen for screen search and the assistant.",
        ),
        glyph: "\u{E8D2}",
        folder: "ocr",
        source: Text::new("PaddlePaddle bei Hugging Face", "PaddlePaddle on Hugging Face"),
        source_url: "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx",
        license: "Apache-2.0",
        terms: None,
        languages: Languages::Latin,
        published: true,
        requires: &[],
        files: &[
            file!("ocr/PP-OCRv5_mobile_det_onnx/inference.onnx", 4_826_518, "a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d", HF_DET, "inference.onnx"),
            file!("ocr/PP-OCRv5_mobile_det_onnx/inference.yml", 903, "98069072e1b6b37d727fd9d9f11725faa46d6ea0de012f2ed26caea011c37699", HF_DET, "inference.yml"),
            file!("ocr/latin_PP-OCRv5_mobile_rec_onnx/inference.onnx", 8_042_023, "7888113072263cb471b93f66dd5e2ad70548dc526fa1ace760d0d973dd121498", HF_REC, "inference.onnx"),
            file!("ocr/latin_PP-OCRv5_mobile_rec_onnx/inference.yml", 6_817, "0bbe984570f597af3638e50bdf2e8276f3ab26a61966096538b3b0d1849f5c84", HF_REC, "inference.yml"),
        ],
        in_use: |c| c.ocr.engine == OcrEngineKind::Paddle,
    },
    Package {
        id: "vad",
        name: Text::new("Spracherkennung: Silero VAD", "Speech recognition: Silero VAD"),
        purpose: Text::new(
            "Erkennt, wann gesprochen wird. Spracherkennung und Weckwort brauchen es.",
            "Detects when someone is speaking. Speech recognition and the wake word need it.",
        ),
        glyph: "\u{E720}",
        folder: "stt/silero-vad",
        source: Text::new("snakers4/silero-vad bei GitHub (v6.3)", "snakers4/silero-vad on GitHub (v6.3)"),
        source_url: "https://github.com/snakers4/silero-vad",
        license: "MIT",
        terms: None,
        languages: Languages::Independent,
        published: true,
        requires: &[],
        files: &[file!("stt/silero-vad/silero_vad.onnx", 2_204_103, "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31", GH_SILERO, "src/silero_vad/data/silero_vad.onnx")],
        in_use: |_| true,
    },
    Package {
        id: "parakeet",
        name: Text::new("Spracherkennung: Parakeet TDT 0.6B v3 (int8)", "Speech recognition: Parakeet TDT 0.6B v3 (int8)"),
        purpose: Text::new(
            "Macht aus Sprache Text. Genauer und schneller als Whisper, braucht beim Diktat etwa 0,8 GB Arbeitsspeicher.",
            "Turns speech into text. More accurate and faster than Whisper, uses about 0.8 GB of memory while dictating.",
        ),
        glyph: "\u{E720}",
        folder: "stt/parakeet-tdt-0.6b-v3-int8",
        source: Text::new(
            "ONNX-Export von NVIDIA Parakeet (istupakov) bei Hugging Face",
            "ONNX export of NVIDIA Parakeet (istupakov) on Hugging Face",
        ),
        source_url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx",
        license: "CC-BY-4.0",
        terms: None,
        languages: Languages::Only(PARAKEET_LANGUAGES),
        published: true,
        requires: &["vad"],
        files: &[
            file!("stt/parakeet-tdt-0.6b-v3-int8/nemo128.onnx", 138_778, "52a876971ab68a567d3654ae5790234601146ca2808381204e00fdc5b99a3c07", HF_PARAKEET, "nemo128.onnx"),
            file!("stt/parakeet-tdt-0.6b-v3-int8/encoder-model.int8.onnx", 636_386_400, "e8d4ad9e39f32d3fa75d7b688bd125fb9e4e471f84ef633254d8407982c80642", HF_PARAKEET, "encoder-model.int8.onnx"),
            file!("stt/parakeet-tdt-0.6b-v3-int8/decoder_joint-model.int8.onnx", 23_543_873, "d72f8bc415771d70a03ce0bc5cb4d585ea1affb38d6c8177b44552915e5863b6", HF_PARAKEET, "decoder_joint-model.int8.onnx"),
            file!("stt/parakeet-tdt-0.6b-v3-int8/vocab.txt", 93_939, "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d", HF_PARAKEET, "vocab.txt"),
            file!("stt/parakeet-tdt-0.6b-v3-int8/config.json", 221, "eaab520009b972fb278a2ecdadb80661031aac7d14cda8b23b6a89eefe1ddd1c", HF_PARAKEET, "config.json"),
        ],
        in_use: |c| c.speech.engine == SpeechEngineKind::Parakeet,
    },
    Package {
        id: "whisper",
        name: Text::new("Spracherkennung: Whisper small (q8_0)", "Speech recognition: Whisper small (q8_0)"),
        purpose: Text::new(
            "Sparsamere Alternative zu Parakeet (etwa 0,45 GB beim Diktat), etwas ungenauer und langsamer.",
            "Lighter alternative to Parakeet (about 0.45 GB while dictating), a little less accurate and slower.",
        ),
        glyph: "\u{E720}",
        folder: "stt/whisper",
        source: Text::new("ggerganov/whisper.cpp bei Hugging Face", "ggerganov/whisper.cpp on Hugging Face"),
        source_url: "https://huggingface.co/ggerganov/whisper.cpp",
        license: "MIT",
        terms: None,
        languages: Languages::Many,
        published: true,
        requires: &["vad"],
        files: &[file!("stt/whisper/ggml-small-q8_0.bin", 264_464_607, "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f", HF_WHISPER, "ggml-small-q8_0.bin")],
        in_use: |c| c.speech.engine == SpeechEngineKind::Whisper,
    },
    Package {
        id: "embed-gemma",
        name: Text::new("Einbettungen: EmbeddingGemma 300M (4 Bit)", "Embeddings: EmbeddingGemma 300M (4-bit)"),
        purpose: Text::new(
            "Findet Notizen nach ihrer Bedeutung, auch wenn andere Wörter darin stehen, auf Deutsch, Englisch und über die Sprachen hinweg. Braucht beim Indexieren etwa 230 MB Arbeitsspeicher.",
            "Finds notes by their meaning, even when they use other words, in German, English and across languages. Uses about 230 MB of memory while indexing.",
        ),
        glyph: "\u{E721}",
        folder: "embed/embeddinggemma-300m",
        source: Text::new("ONNX-Export von Google EmbeddingGemma (onnx-community) bei Hugging Face", "ONNX export of Google EmbeddingGemma (onnx-community) on Hugging Face"),
        source_url: "https://huggingface.co/onnx-community/embeddinggemma-300m-ONNX",
        license: "Gemma Terms of Use",
        terms: Some(GEMMA_TERMS),
        languages: Languages::Many,
        published: true,
        requires: &[],
        files: &[
            file!("embed/embeddinggemma-300m/model_q4.onnx", 519_322, "ad1dfee81a70f7944b9b9d1cc6e48075b832881cf33fab2f2b248be78f3f0043", HF_GEMMA, "onnx/model_q4.onnx"),
            file!("embed/embeddinggemma-300m/model_q4.onnx_data", 196_725_760, "599962c3143b040de2dd05e5975be3e9091dd067cacc6a8f7186e3203bab9e02", HF_GEMMA, "onnx/model_q4.onnx_data"),
            file!("embed/embeddinggemma-300m/tokenizer.json", 20_323_312, "4dda02faaf32bc91031dc8c88457ac272b00c1016cc679757d1c441b248b9c47", HF_GEMMA, "tokenizer.json"),
        ],
        in_use: |c| c.runtime.embed.model == EmbedModelKind::Gemma,
    },
    Package {
        id: "embed-e5",
        name: Text::new("Einbettungen: multilingual-e5-small (int8)", "Embeddings: multilingual-e5-small (int8)"),
        purpose: Text::new(
            "Kleinere Alternative zu EmbeddingGemma: indexiert fünf- bis siebenmal schneller, findet etwas weniger, vor allem über Sprachgrenzen. Braucht etwa 400 MB Arbeitsspeicher.",
            "Smaller alternative to EmbeddingGemma: indexes five to seven times faster, finds a little less, especially across languages. Uses about 400 MB of memory.",
        ),
        glyph: "\u{E721}",
        folder: "embed/multilingual-e5-small",
        source: Text::new("intfloat/multilingual-e5-small (ONNX von Xenova) bei Hugging Face", "intfloat/multilingual-e5-small (ONNX by Xenova) on Hugging Face"),
        source_url: "https://huggingface.co/intfloat/multilingual-e5-small",
        license: "MIT",
        terms: None,
        languages: Languages::Many,
        published: true,
        requires: &[],
        files: &[
            file!("embed/multilingual-e5-small/model_quantized.onnx", 118_308_185, "f80102d3f2a1229f387d3c81909990d8945513e347b0eab049f7de3c6f98c193", HF_E5_ONNX, "onnx/model_quantized.onnx"),
            file!("embed/multilingual-e5-small/tokenizer.json", 17_082_730, "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39", HF_E5, "tokenizer.json"),
        ],
        in_use: |c| c.runtime.embed.model == EmbedModelKind::E5,
    },
    // Only the shared feature front end of openWakeWord: an ONNX mel spectrogram with
    // fixed parameters and Google's speech_embedding (Apache 2.0 on TF Hub). Its
    // pretrained wake words are CC BY-NC-SA and are never used. Licence notes in
    // `spikes/wakeword/RESULTS.md` and `docs/runtime-api.md`.
    Package {
        id: "wakeword",
        name: Text::new("Weckwort: Merkmale (openWakeWord)", "Wake word: openWakeWord features"),
        purpose: Text::new(
            "Vergleicht das Mikrofon mit deinen Aufnahmen des Weckworts. Klein, läuft nur, solange ein Programm zuhört.",
            "Compares the microphone with your recordings of the wake word. Small, runs only while a program listens.",
        ),
        glyph: "\u{E8D6}",
        folder: "wakeword/openwakeword-0.5.1",
        source: Text::new(
            "dscripka/openWakeWord bei GitHub (v0.5.1, nur der Merkmalteil)",
            "dscripka/openWakeWord on GitHub (v0.5.1, feature models only)",
        ),
        source_url: "https://github.com/dscripka/openWakeWord",
        license: "Apache-2.0",
        terms: None,
        languages: Languages::Independent,
        published: true,
        requires: &["vad"],
        files: &[
            file!("wakeword/openwakeword-0.5.1/melspectrogram.onnx", 1_087_958, "ba2b0e0f8b7b875369a2c89cb13360ff53bac436f2895cced9f479fa65eb176f", GH_OWW, "melspectrogram.onnx"),
            file!("wakeword/openwakeword-0.5.1/embedding_model.onnx", 1_326_578, "70d164290c1d095d1d4ee149bc5e00543250a7316b59f31d056cff7bd3075c1f", GH_OWW, "embedding_model.onnx"),
        ],
        in_use: |c| c.wakeword.enabled,
    },
    Package {
        id: "photos",
        name: Text::new("Fotosuche: SigLIP 2 B/16 (4 Bit)", "Photo search: SigLIP 2 B/16 (4-bit)"),
        purpose: Text::new(
            "Findet Fotos nach ihrem Inhalt, auf Deutsch und Englisch, und vergibt Schlagwörter. Braucht beim Indexieren etwa 120 MB und bei der Suche etwa 300 MB Arbeitsspeicher.",
            "Finds photos by what they show, in German and English, and tags them. Uses about 120 MB of memory while indexing and about 300 MB while searching.",
        ),
        glyph: "\u{E91B}",
        folder: "photos/siglip2-b16-224",
        source: Text::new(
            "Google SigLIP 2 (ONNX von onnx-community bei Hugging Face; Textturm mit int8-Tokentabelle aus dem Emberwick-Release bei GitHub)",
            "Google SigLIP 2 (ONNX by onnx-community on Hugging Face; text tower with an int8 token table from the Emberwick release on GitHub)",
        ),
        source_url: "https://github.com/johnnyjack123/emberwick/releases/tag/models-siglip2-b16-224-v1",
        license: "Apache-2.0",
        terms: None,
        languages: Languages::Many,
        published: true,
        requires: &[],
        files: &[
            file!("photos/siglip2-b16-224/vision_model_q4.onnx", 63_267_466, "03e61be280fb24114facd87a1e1e6b2b654aad49845686da2f930c72740914aa", HF_SIGLIP, "onnx/vision_model_q4.onnx"),
            file!("photos/siglip2-b16-224/text_model_q4g8.onnx", 252_856_079, "add9fdb8bb6dc319ee3d06433d7bdb4577fdccb4415518b2a33fa25c2bdc79aa", GH_SIGLIP, "text_model_q4g8.onnx"),
            file!("photos/siglip2-b16-224/tokenizer.json", 34_363_039, "cb9140fae3ac5122c972d37adf83e1248471a38147ad76f8215c8872c6fd8322", HF_SIGLIP, "tokenizer.json"),
        ],
        in_use: |c| c.runtime.photos.enabled,
    },
    // Read-aloud voices (Pocket TTS): the audio decoder all languages share, and one package
    // per language. Licence and changes in each package's NOTICE.md; Kyutai's rules for use
    // are in `docs/runtime-api.md` (tts).
    Package {
        id: "tts-pocket-mimi",
        name: Text::new("Vorlesen: Pocket TTS, Audio-Decoder", "Read aloud: Pocket TTS audio decoder"),
        purpose: Text::new(
            "Macht aus dem, was die Stimmen sprechen, hörbaren Ton. Alle Sprachen der lokalen Stimmen brauchen ihn.",
            "Turns what the voices say into sound. Every language of the local voices needs it.",
        ),
        glyph: "\u{E767}",
        folder: "tts/pocket-mimi",
        source: POCKET_SOURCE,
        source_url: "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning",
        license: "CC-BY-4.0",
        terms: None,
        languages: Languages::Independent,
        published: true,
        requires: &[],
        files: &[
            file!("tts/pocket-mimi/LICENSE.txt", 18_657, "9ba9550ad48438d0836ddab3da480b3b69ffa0aac7b7878b5a0039e7ab429411", GH_POCKET_MIMI, "LICENSE.txt"),
            file!("tts/pocket-mimi/mimi_decoder.onnx", 41_272_537, "fcc7475c53becb57869ff75272fecc4cb6fbf4013ca10168e97d3064264bc5d1", GH_POCKET_MIMI, "mimi_decoder.onnx"),
            file!("tts/pocket-mimi/NOTICE.md", 1_141, "3bc11e2e21f8b47f0282cef4044b1a813efaf384d4006c00cfb32eb6d662466a", GH_POCKET_MIMI, "NOTICE.md"),
        ],
        in_use: |c| c.runtime.tts.enabled && c.runtime.languages.iter().any(|l| TTS_LANGUAGES.contains(&l.as_str())),
    },
    Package {
        id: "tts-pocket-de",
        name: Text::new("Vorlesen: Pocket TTS, Deutsch (int8)", "Read aloud: Pocket TTS, German (int8)"),
        purpose: Text::new(
            "Natürlich klingende Stimmen, die auf dem Rechner laufen: George, Vera, Caro Davy und Bill Boerst. Beginnt fast sofort zu sprechen und braucht dabei etwa 250 MB Arbeitsspeicher, zusammen mit Englisch etwa 400 MB.",
            "Natural-sounding voices that run on this PC: George, Vera, Caro Davy and Bill Boerst. Starts speaking almost at once and uses about 250 MB of memory meanwhile, about 400 MB together with English.",
        ),
        glyph: "\u{E767}",
        folder: "tts/pocket-de",
        source: POCKET_SOURCE,
        source_url: "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning",
        license: "CC-BY-4.0",
        terms: None,
        languages: Languages::Only(&["de"]),
        published: true,
        requires: &["tts-pocket-mimi"],
        files: &[
            file!("tts/pocket-de/config.json", 2_251, "2914603e90b9e6893f33f4d8a017ddca803eea59b36418b598fb1d63e7988daa", GH_POCKET_DE, "config.json"),
            file!("tts/pocket-de/flow_lm_int8.onnx", 102_150_629, "9a03480080a6ef0e993c1b9108491025e84a9a7175bd6ef6b3c544639c0f8701", GH_POCKET_DE, "flow_lm_int8.onnx"),
            file!("tts/pocket-de/LICENSE.txt", 18_657, "9ba9550ad48438d0836ddab3da480b3b69ffa0aac7b7878b5a0039e7ab429411", GH_POCKET_DE, "LICENSE.txt"),
            file!("tts/pocket-de/NOTICE.md", 2_719, "135648458e2650b14095751f9c536679a0ff6baa1296c6b574b11762c6e6caf1", GH_POCKET_DE, "NOTICE.md"),
            file!("tts/pocket-de/tokenizer.json", 245_966, "2d77849811e3d1b6ae80e5b11b203f57e1847901104d8a0573b34f46f8dddb53", GH_POCKET_DE, "tokenizer.json"),
            file!("tts/pocket-de/voices/bill_boerst.safetensors", 3_269_664, "8d883ee32c2d8bc6848ce225508473a0e1399190e6b3634b366267aa80629a1b", GH_POCKET_DE, "bill_boerst.safetensors"),
            file!("tts/pocket-de/voices/caro_davy.safetensors", 2_532_376, "edc39e46b05437c9afd16fb05cfe9afbcf0bf1416ea67f59dd5b944cc3d4efcf", GH_POCKET_DE, "caro_davy.safetensors"),
            file!("tts/pocket-de/voices/george.safetensors", 2_950_168, "0e201a59392ed6224d603845a789dbcde7e532b37f1114fdad52db7e3b7c1f36", GH_POCKET_DE, "george.safetensors"),
            file!("tts/pocket-de/voices/vera.safetensors", 3_343_392, "9a0f23ed79354cad33b3f79b57aa4f781a37f78164732104c3bbf19a2192c246", GH_POCKET_DE, "vera.safetensors"),
        ],
        in_use: |c| c.runtime.tts.enabled && c.runtime.languages.iter().any(|l| l == "de"),
    },
    Package {
        id: "tts-pocket-en",
        name: Text::new("Vorlesen: Pocket TTS, Englisch (int8)", "Read aloud: Pocket TTS, English (int8)"),
        purpose: Text::new(
            "Dieselben Stimmen auf Englisch. Englische Sätze in einer Antwort liest dann die englische Stimme.",
            "The same voices in English. English sentences in an answer are then read by the English voice.",
        ),
        glyph: "\u{E767}",
        folder: "tts/pocket-en",
        source: POCKET_SOURCE,
        source_url: "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning",
        license: "CC-BY-4.0",
        terms: None,
        languages: Languages::Only(&["en"]),
        published: true,
        requires: &["tts-pocket-mimi"],
        files: &[
            file!("tts/pocket-en/config.json", 2_106, "b74c43f7965196d736e07eba539b7d6fb4417482f4d9ab0597bacbc72031a713", GH_POCKET_EN, "config.json"),
            file!("tts/pocket-en/flow_lm_int8.onnx", 102_150_629, "1a8f71ad95172ea8e410d82b5a81dd73c97ba9924028d3b43eb02042d54035b8", GH_POCKET_EN, "flow_lm_int8.onnx"),
            file!("tts/pocket-en/LICENSE.txt", 18_657, "9ba9550ad48438d0836ddab3da480b3b69ffa0aac7b7878b5a0039e7ab429411", GH_POCKET_EN, "LICENSE.txt"),
            file!("tts/pocket-en/NOTICE.md", 2_721, "cca83139f1890f083d6354168979e8af1bd8fd106b10f92f74a62a57e6494616", GH_POCKET_EN, "NOTICE.md"),
            file!("tts/pocket-en/tokenizer.json", 245_020, "f498428e1eafee50492f7be13dc9bfafcfc12e508cd0eb1b01c92ecd5d8c6687", GH_POCKET_EN, "tokenizer.json"),
            file!("tts/pocket-en/voices/bill_boerst.safetensors", 3_269_664, "de267fc1882981e4f2ae1a0846eaf7538cec977d59e5ceed0f1f84deca2070bb", GH_POCKET_EN, "bill_boerst.safetensors"),
            file!("tts/pocket-en/voices/caro_davy.safetensors", 2_532_376, "6482c61e40b9bf99a8aac31437ee23e375ddada471891d9c5723a50685d61180", GH_POCKET_EN, "caro_davy.safetensors"),
            file!("tts/pocket-en/voices/george.safetensors", 2_950_168, "f39315f6b326a337998ed329e990d66c2bc30a2cd49ee3cd051c48531000c51f", GH_POCKET_EN, "george.safetensors"),
            file!("tts/pocket-en/voices/vera.safetensors", 3_343_392, "7d9565a2daa02cfa875c4251eb09fa3d55b5782484d7e61a451a22e9214a2d8a", GH_POCKET_EN, "vera.safetensors"),
        ],
        in_use: |c| c.runtime.tts.enabled && c.runtime.languages.iter().any(|l| l == "en"),
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Complete,
    Missing,
    Incomplete,
}

#[derive(Clone, Debug)]
pub struct Scan {
    pub state: State,
    /// Bytes on disk of the package's files.
    pub present: u64,
    /// Bytes of the files that are missing or have the wrong size: what a download
    /// fetches.
    pub missing: u64,
    /// Files that are missing or have the wrong size.
    pub problems: Vec<String>,
}

impl Package {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn by_id(id: &str) -> Option<&'static Package> {
        PACKAGES.iter().find(|p| p.id == id)
    }

    /// Files that are missing or have the wrong size.
    pub fn incomplete_files(&self, dir: &Path) -> Vec<&'static ModelFile> {
        self.files
            .iter()
            .filter(|f| files::metadata(f.path(dir)).map(|m| m.size).ok() != Some(f.size))
            .collect()
    }

    /// Cheap check by presence and size; hashing is [`verify`].
    pub fn scan(&self, dir: &Path) -> Scan {
        let mut present = 0;
        let mut missing = 0;
        let mut found = 0;
        let mut problems = Vec::new();
        for f in self.files {
            match files::metadata(f.path(dir)) {
                Ok(m) if m.size == f.size => {
                    present += m.size;
                    found += 1;
                }
                Ok(m) => {
                    present += m.size;
                    missing += f.size;
                    found += 1;
                    problems.push(tr!(
                        "{f} hat die falsche Größe",
                        "{f} has the wrong size",
                        f = file_name(f.rel)
                    ));
                }
                Err(_) => {
                    missing += f.size;
                    problems.push(tr!("{f} fehlt", "{f} is missing", f = file_name(f.rel)));
                }
            }
        }
        let state = match (found, problems.is_empty()) {
            (_, true) => State::Complete,
            (0, _) => State::Missing,
            _ => State::Incomplete,
        };
        Scan {
            state,
            present,
            missing,
            problems,
        }
    }

    /// One line per file: name, size and whether it is there.
    pub fn file_list(&self, dir: &Path) -> String {
        self.files
            .iter()
            .map(|f| {
                let mark = match files::metadata(f.path(dir)).map(|m| m.size) {
                    Ok(len) if len == f.size => "✓",
                    Ok(_) => "≠",
                    Err(_) => "–",
                };
                format!("{mark} {}  ({})", f.rel, human_size(f.size))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The packages it needs, directly or through others, each once and every one
    /// after its own requirements (the order to download them in).
    pub fn requirements(&self) -> Vec<&'static Package> {
        let mut out = Vec::new();
        for id in self.requires {
            if let Some(p) = Package::by_id(id) {
                push_with_requirements(p, &mut out);
            }
        }
        out
    }

    /// Its requirements, then itself: what [`download()`] fetches.
    pub fn with_requirements(&'static self) -> Vec<&'static Package> {
        let mut out = Vec::new();
        push_with_requirements(self, &mut out);
        out
    }

    /// The packages that name it in [`Package::requires`].
    pub fn required_by(&self) -> Vec<&'static Package> {
        PACKAGES
            .iter()
            .filter(|p| p.requires.contains(&self.id))
            .collect()
    }

    /// Size of it and its requirements: what a first download costs ("155 MB including the
    /// audio decoder").
    pub fn total_size_with_requirements(&self) -> u64 {
        self.total_size() + self.requirements().iter().map(|p| p.total_size()).sum::<u64>()
    }

    /// Bytes [`download()`] would fetch now: the files of it and its requirements that are
    /// missing or have the wrong size.
    pub fn download_size(&self, dir: &Path) -> u64 {
        std::iter::once(self)
            .chain(self.requirements())
            .flat_map(|p| p.incomplete_files(dir))
            .map(|f| f.size)
            .sum()
    }

    /// [`Package::scan`] that counts the requirements: complete only when they are
    /// complete as well. Its own files decide between missing and incomplete, so a
    /// missing package is never "incomplete" because another one is on disk.
    pub fn scan_with_requirements(&self, dir: &Path) -> Scan {
        let mut scan = self.scan(dir);
        if scan.state == State::Missing {
            return scan;
        }
        for p in self.requirements() {
            let req = p.scan(dir);
            if req.state != State::Complete {
                scan.state = State::Incomplete;
                scan.problems.extend(req.problems);
            }
        }
        scan
    }

    /// Whether these settings use it, itself or through a package that requires it.
    pub fn needed(&self, cfg: &Config) -> bool {
        (self.in_use)(cfg) || self.required_by().iter().any(|p| p.needed(cfg))
    }
}

fn push_with_requirements(p: &'static Package, out: &mut Vec<&'static Package>) {
    if out.iter().any(|q| q.id == p.id) {
        return;
    }
    for id in p.requires {
        if let Some(r) = Package::by_id(id) {
            push_with_requirements(r, out);
        }
    }
    out.push(p);
}

/// The packages to fetch for `ids`: each with its requirements, every package once and
/// after its requirements. Unknown ids are left out.
pub fn download_plan(ids: &[&str]) -> Vec<&'static Package> {
    let mut out = Vec::new();
    for p in ids.iter().filter_map(|id| Package::by_id(id)) {
        push_with_requirements(p, &mut out);
    }
    out
}

/// What removing `pkg` takes away: the package and those of its requirements that no
/// other package on disk (complete or not) still needs. Removing the last voice
/// language takes the audio decoder along; removing one of two keeps it.
pub fn removal_plan(pkg: &'static Package, dir: &Path) -> Vec<&'static Package> {
    removal_plan_by(pkg, |p| p.scan(dir).state != State::Missing)
}

pub(crate) fn removal_plan_by(
    pkg: &'static Package,
    on_disk: impl Fn(&Package) -> bool,
) -> Vec<&'static Package> {
    let mut out = vec![pkg];
    // Deepest requirements last, so a requirement is judged after everything that
    // could still need it has been decided.
    let mut candidates = pkg.requirements();
    candidates.reverse();
    for r in candidates {
        let still_needed = r
            .required_by()
            .into_iter()
            .any(|d| !out.iter().any(|o| o.id == d.id) && on_disk(d));
        if !still_needed && on_disk(r) {
            out.push(r);
        }
    }
    out
}

/// Packages on disk that need `pkg`: removing it alone would break them.
pub fn dependents_on_disk(pkg: &Package, dir: &Path) -> Vec<&'static Package> {
    pkg.required_by()
        .into_iter()
        .filter(|p| p.scan(dir).state != State::Missing)
        .collect()
}

fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// "4,8 MB", "636 MB", "1,2 GB" (decimal units, like Explorer's sizes in the
/// download dialogs of browsers).
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    let b = bytes as f64;
    let (value, unit) = if b >= KB * KB * KB {
        (b / (KB * KB * KB), "GB")
    } else if b >= KB * KB {
        (b / (KB * KB), "MB")
    } else if b >= KB {
        (b / KB, "KB")
    } else {
        return format!("{bytes} B");
    };
    let text = if value >= 100.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    };
    format!("{} {unit}", emberwick_core::i18n::decimal(&text))
}

/// Files in the models folder that belong to no package (other model variants,
/// leftovers), with their sizes.
pub fn extra_files(dir: &Path) -> Vec<(String, u64)> {
    // Compared by the path relative to `dir`, built from the entry names: a listing returns
    // resolved paths (long names instead of 8.3 short forms), which need not start with `dir`.
    let known: Vec<&str> = PACKAGES.iter().flat_map(|p| p.files.iter().map(|f| f.rel)).collect();
    let mut out = Vec::new();
    walk(dir, "", 0, &known, &mut out);
    out.sort();
    out
}

fn walk(dir: &Path, rel: &str, depth: usize, known: &[&str], out: &mut Vec<(String, u64)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = files::list_dir(dir) else {
        return;
    };
    for entry in entries {
        let Some(name) = entry.path.file_name() else { continue };
        let name = name.to_string_lossy();
        let rel = if rel.is_empty() { name.into_owned() } else { format!("{rel}/{name}") };
        if entry.kind == files::Kind::Dir {
            walk(&entry.path, &rel, depth + 1, known, out);
            continue;
        }
        let Ok(meta) = files::metadata(&entry.path) else { continue };
        // Windows compares names without regard to case.
        if meta.kind == files::Kind::File && !known.iter().any(|k| k.eq_ignore_ascii_case(&rel)) {
            // Model cards and notes next to the models are not worth listing.
            if !rel.to_ascii_lowercase().ends_with("readme.md") {
                out.push((rel, meta.size));
            }
        }
    }
}

/// Hashes every present file. `Ok` lists the files whose hash is wrong.
pub fn verify(
    pkg: &Package,
    dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Vec<String>, String> {
    let present: Vec<&ModelFile> = pkg.files.iter().filter(|f| files::is_file(f.path(dir))).collect();
    let total: u64 = present.iter().map(|f| f.size).sum();
    let mut done = 0u64;
    let mut bad = Vec::new();
    for f in present {
        let hash =
            crate::download::hash_file(&f.path(dir), cancel, &mut |n| progress(done + n, total))
                .map_err(|e| {
                    tr!(
                        "{f} kann nicht gelesen werden: {e}",
                        "Can't read {f}: {e}",
                        f = file_name(f.rel),
                        e = e
                    )
                })?;
        let Some(hash) = hash else {
            return Err(download::CANCELLED.get().into());
        };
        if !hash.eq_ignore_ascii_case(f.sha256) {
            bad.push(file_name(f.rel).to_string());
        }
        done += f.size;
    }
    Ok(bad)
}

/// Downloads the files of `pkg` and of its [`Package::requirements`] that are missing or
/// have the wrong size, requirements first, plus the files of `pkg` named in `force` (by
/// file name; those failed verification). `progress` counts all of them together.
pub fn download(
    pkg: &Package,
    dir: &Path,
    force: &[String],
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let requirements = pkg.requirements();
    if !pkg.published || requirements.iter().any(|p| !p.published) {
        return Err(not_published());
    }
    let mut todo: Vec<&ModelFile> = requirements
        .iter()
        .flat_map(|p| p.incomplete_files(dir))
        .chain(pkg.incomplete_files(dir))
        .collect();
    for f in pkg.files {
        if force.iter().any(|n| n == file_name(f.rel)) && !todo.iter().any(|t| t.rel == f.rel) {
            todo.push(f);
        }
    }
    let total: u64 = todo.iter().map(|f| f.size).sum();
    if let Some(free) = free_disk_space(dir) {
        // Room for the file plus some slack for the file system.
        let needed = total + 64 * 1024 * 1024;
        if free < needed {
            return Err(tr!(
                "Nicht genug Speicherplatz: benötigt {needed}, frei {free}.",
                "Not enough disk space: {needed} needed, {free} free.",
                needed = human_size(needed),
                free = human_size(free)
            ));
        }
    }
    let agent = crate::http::agent(Some(crate::download::STALL));
    let mut done = 0u64;
    for f in todo {
        let expected = crate::download::Expected {
            size: f.size,
            sha256: f.sha256,
        };
        crate::download::fetch(
            &agent,
            &f.url(),
            &f.path(dir),
            &expected,
            cancel,
            &mut |n| progress(done + n, total),
        )
        .map_err(|e| format!("{}: {e}", file_name(f.rel)))?;
        done += f.size;
        emberwick_core::info!("Modell geladen: {}", f.rel);
    }
    Ok(())
}

/// Why a package that is not online yet can't be downloaded.
pub fn not_published() -> String {
    tr!(
        "Dieses Paket ist noch nicht veröffentlicht und lässt sich deshalb nicht herunterladen.",
        "This package isn't published yet, so it can't be downloaded."
    )
    .into()
}

/// Free bytes for the current user on the volume holding `path` (or its nearest
/// existing parent).
pub fn free_disk_space(path: &Path) -> Option<u64> {
    let mut dir = path;
    while files::probe(dir).is_none() {
        dir = dir.parent()?;
    }
    let mut free = 0u64;
    // SAFETY: the out-pointer is a local.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }
        .ok()
        .map(|_| free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_table_is_consistent() {
        for p in PACKAGES {
            assert!(!p.files.is_empty(), "{}", p.id);
            for f in p.files {
                assert!(
                    f.rel.starts_with(p.folder),
                    "{} outside {}",
                    f.rel,
                    p.folder
                );
                assert_eq!(f.sha256.len(), 64, "{}", f.rel);
                assert!(files::safe_join(r"C:\m", f.rel).is_ok(), "{}", f.rel);
                assert!(f.url().starts_with("https://"), "{}", f.rel);
                assert!(f.url().ends_with(file_name(f.rel)) || f.rel.ends_with("silero_vad.onnx"));
            }
        }
        // Only Gemma's own terms need a note; everything else is an open licence.
        for p in PACKAGES {
            assert_eq!(p.terms.is_some(), p.license.starts_with("Gemma"), "{}", p.id);
        }
        // The paths the engines load from (emberwick-ocr, emberwick-speech, the runtime's
        // embeddings) must be covered.
        let rels: Vec<&str> = PACKAGES
            .iter()
            .flat_map(|p| p.files.iter().map(|f| f.rel))
            .collect();
        for needed in [
            "ocr/PP-OCRv5_mobile_det_onnx/inference.onnx",
            "ocr/latin_PP-OCRv5_mobile_rec_onnx/inference.yml",
            "stt/silero-vad/silero_vad.onnx",
            "stt/parakeet-tdt-0.6b-v3-int8/encoder-model.int8.onnx",
            "stt/whisper/ggml-small-q8_0.bin",
            "embed/embeddinggemma-300m/model_q4.onnx_data",
            "embed/multilingual-e5-small/model_quantized.onnx",
            "wakeword/openwakeword-0.5.1/melspectrogram.onnx",
            "wakeword/openwakeword-0.5.1/embedding_model.onnx",
            "photos/siglip2-b16-224/vision_model_q4.onnx",
            "photos/siglip2-b16-224/text_model_q4g8.onnx",
            "photos/siglip2-b16-224/tokenizer.json",
            "tts/pocket-mimi/mimi_decoder.onnx",
            "tts/pocket-de/flow_lm_int8.onnx",
            "tts/pocket-en/voices/george.safetensors",
        ] {
            assert!(rels.contains(&needed), "{needed}");
        }
        // Self-made packages carry their licence and attribution (CC BY 4.0 requires it).
        for p in PACKAGES.iter().filter(|p| p.id.starts_with("tts-")) {
            for name in ["NOTICE.md", "LICENSE.txt"] {
                assert!(p.files.iter().any(|f| file_name(f.rel) == name), "{} {name}", p.id);
            }
        }
        for code in TTS_LANGUAGES {
            let p = tts_package(code).unwrap();
            assert!(p.languages.covers(code) && !p.languages.covers("fr"), "{code}");
        }
    }

    #[test]
    fn requirements_exist_and_never_form_a_cycle() {
        fn visit(p: &Package, path: &mut Vec<&'static str>) {
            for id in p.requires {
                assert!(!path.contains(id), "cycle: {path:?} -> {id}");
                let r = Package::by_id(id).unwrap_or_else(|| panic!("{}: unknown {id}", p.id));
                path.push(r.id);
                visit(r, path);
                path.pop();
            }
        }
        for p in PACKAGES {
            assert!(!p.requires.contains(&p.id), "{} requires itself", p.id);
            visit(p, &mut vec![p.id]);
            // Every requirement comes before what needs it, and nothing twice.
            let order = p.with_requirements();
            assert_eq!(order.last().unwrap().id, p.id);
            for (i, q) in order.iter().enumerate() {
                assert!(order[..i].iter().all(|o| o.id != q.id), "{} twice", q.id);
                for id in q.requires {
                    assert!(order[..i].iter().any(|o| o.id == *id), "{id} after {}", q.id);
                }
            }
        }
    }

    #[test]
    fn the_voices_and_the_wake_word_name_what_they_share() {
        let ids = |v: Vec<&Package>| v.iter().map(|p| p.id).collect::<Vec<_>>();
        let de = Package::by_id("tts-pocket-de").unwrap();
        assert_eq!(ids(de.requirements()), ["tts-pocket-mimi"]);
        assert_eq!(ids(Package::by_id("wakeword").unwrap().requirements()), ["vad"]);
        assert_eq!(
            ids(Package::by_id("tts-pocket-mimi").unwrap().required_by()),
            ["tts-pocket-de", "tts-pocket-en"]
        );
        let mimi_size = Package::by_id("tts-pocket-mimi").unwrap().total_size();
        assert_eq!(de.total_size_with_requirements(), de.total_size() + mimi_size);
        // A plan names each package once, requirements first, unknown ids left out.
        assert_eq!(
            ids(download_plan(&["tts-pocket-de", "tts-pocket-en", "nope", "tts-pocket-mimi"])),
            ["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"]
        );
        assert_eq!(ids(download_plan(&["parakeet", "wakeword"])), ["vad", "parakeet", "wakeword"]);
        // The decoder is in use as long as a language is.
        let mut cfg = Config::default();
        let mimi = Package::by_id("tts-pocket-mimi").unwrap();
        assert!(mimi.needed(&cfg));
        cfg.runtime.languages = vec!["en".into()];
        assert!(mimi.needed(&cfg) && !de.needed(&cfg));
        cfg.runtime.tts.enabled = false;
        assert!(!mimi.needed(&cfg));
    }

    #[test]
    fn removal_keeps_what_another_package_needs() {
        let ids = |v: Vec<&Package>| v.iter().map(|p| p.id).collect::<Vec<_>>();
        let pkg = |id| Package::by_id(id).unwrap();
        let only = |on: &'static [&'static str]| move |p: &Package| on.contains(&p.id);
        let all = only(&["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"]);
        assert_eq!(ids(removal_plan_by(pkg("tts-pocket-de"), all)), ["tts-pocket-de"]);
        let one = only(&["tts-pocket-mimi", "tts-pocket-de"]);
        assert_eq!(
            ids(removal_plan_by(pkg("tts-pocket-de"), one)),
            ["tts-pocket-de", "tts-pocket-mimi"]
        );
        // A requirement that is not on disk is not removed again.
        let no_decoder = only(&["tts-pocket-de"]);
        assert_eq!(ids(removal_plan_by(pkg("tts-pocket-de"), no_decoder)), ["tts-pocket-de"]);
        // The wake word leaves the voice activity detector to speech recognition.
        let speech = only(&["vad", "parakeet", "wakeword"]);
        assert_eq!(ids(removal_plan_by(pkg("wakeword"), speech)), ["wakeword"]);
        let alone = only(&["vad", "wakeword"]);
        assert_eq!(ids(removal_plan_by(pkg("wakeword"), alone)), ["wakeword", "vad"]);
    }

    #[test]
    fn a_package_is_complete_only_with_its_requirements() {
        let tmp = files::TestDir::new("models-requires");
        let dir = tmp.join("models");
        let [mimi, de] = ["tts-pocket-mimi", "tts-pocket-de"].map(|id| Package::by_id(id).unwrap());
        assert_eq!(de.scan_with_requirements(&dir).state, State::Missing);
        assert_eq!(de.download_size(&dir), de.total_size_with_requirements());
        // Write placeholders of the right size: scanning goes by size, not by hash.
        for f in de.files {
            let path = f.path(&dir);
            files::create_dirs(path.parent().unwrap()).unwrap();
            let file = files::open(&path, files::OpenMode::Write).unwrap();
            file.set_len(f.size).unwrap();
        }
        assert_eq!(de.scan(&dir).state, State::Complete);
        let scan = de.scan_with_requirements(&dir);
        assert_eq!(scan.state, State::Incomplete);
        assert_eq!(scan.problems.len(), mimi.files.len());
        assert_eq!(de.download_size(&dir), mimi.total_size());
        assert_eq!(ids_of(dependents_on_disk(mimi, &dir)), ["tts-pocket-de"]);
    }

    fn ids_of(v: Vec<&Package>) -> Vec<&'static str> {
        v.iter().map(|p| p.id).collect()
    }

    #[test]
    fn unpublished_packages_are_not_downloaded() {
        let tmp = files::TestDir::new("models-unpublished");
        let dir = tmp.join("models");
        // Every package is published now; the guard still has to hold for the next one.
        let p = Package { published: false, terms: None, ..*Package::by_id("tts-pocket-mimi").unwrap() };
        let r = download(&p, &dir, &[], &std::sync::atomic::AtomicBool::new(false), &mut |_, _| {});
        assert_eq!(r, Err(not_published()));
        assert!(!files::is_dir(&dir), "nothing was created");
    }

    #[test]
    fn languages_tell_what_a_model_covers() {
        let parakeet = Package::by_id("parakeet").unwrap().languages;
        assert!(parakeet.covers("de") && parakeet.covers("EN") && !parakeet.covers("ja"));
        assert!(Languages::Many.covers("ja"));
        assert!(Languages::Latin.covers("de"));
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(parakeet.describe(), "25 europäische Sprachen");
        assert_eq!(Languages::Only(&["de", "en"]).describe(), "Deutsch, Englisch");
    }

    #[test]
    fn scan_tells_missing_from_incomplete() {
        let tmp = files::TestDir::new("models-scan");
        let dir = tmp.join("models");
        let vad = Package::by_id("vad").unwrap();
        assert_eq!(vad.scan(&dir).state, State::Missing);
        let ocr = Package::by_id("ocr").unwrap();
        let yml = &ocr.files[1];
        files::create_dirs(yml.path(&dir).parent().unwrap()).unwrap();
        files::write(yml.path(&dir), vec![b'x'; yml.size as usize]).unwrap();
        let scan = ocr.scan(&dir);
        assert_eq!(scan.state, State::Incomplete);
        assert_eq!(scan.problems.len(), 3);
        assert_eq!(ocr.incomplete_files(&dir).len(), 3);
        // Right size, wrong content: only hashing finds it.
        let bad = verify(
            ocr,
            &dir,
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(bad, ["inference.yml"]);
        files::write(dir.join("ocr").join("extra.onnx"), b"1234").unwrap();
        assert_eq!(extra_files(&dir), [("ocr/extra.onnx".to_string(), 4)]);
    }

    #[test]
    fn free_space_is_known_for_missing_folders() {
        let dir = files::TestDir::new("models-free");
        assert!(free_disk_space(&dir.join("gibt-es").join("nicht")).is_some());
    }

    #[test]
    fn sizes_read_like_explorer() {
        assert_eq!(human_size(903), "903 B");
        assert_eq!(human_size(4_826_518), "4,8 MB");
        assert_eq!(human_size(636_386_400), "636 MB");
        assert_eq!(human_size(1_393_389_769), "1,4 GB");
    }

    /// Checks the real files of a development checkout, if present. Hashing all
    /// packages reads about 1 GB, so it is opt-in: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn local_models_match_the_pinned_hashes() {
        let dir = emberwick_core::paths::models_dir();
        for p in PACKAGES {
            if p.scan(&dir).state != State::Complete {
                eprintln!("{}: not complete in {}", p.id, dir.display());
                continue;
            }
            let bad = verify(
                p,
                &dir,
                &std::sync::atomic::AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap();
            assert!(bad.is_empty(), "{}: {bad:?}", p.id);
        }
    }
}
