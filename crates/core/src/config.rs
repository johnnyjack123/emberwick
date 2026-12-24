//! User settings, stored as TOML in [`crate::paths::config_file`].
//!
//! Field doc comments are user-visible: the client app shows them as labels and help
//! texts. Each is German, followed by its English version on a line starting with
//! `en:` (the build script of the client app reads both).
//!
//! Loading never fails: a missing file gives the defaults, and a broken value only
//! resets that value (or its section), with the problem reported to the caller.
//! Unknown keys are ignored so older builds can read newer files.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::i18n::{Lang, Text};
use crate::tr;

/// Bumped when a field changes meaning; [`migrate`] upgrades older files.
pub const SCHEMA_VERSION: u32 = 1;

/// Alle Einstellungen der App.
/// en: All settings of the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Version des Dateiformats. Wird von der App gepflegt.
    /// en: Version of the file format. Maintained by the app.
    pub schema_version: u32,
    pub hotkeys: Hotkeys,
    pub launcher: Launcher,
    pub assistant: Assistant,
    pub speech: Speech,
    pub wakeword: WakeWord,
    pub tts: Tts,
    pub ocr: Ocr,
    pub circle: Circle,
    pub history: History,
    pub runtime: Runtime,
    pub ui: Ui,
    pub general: General,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            hotkeys: Hotkeys::default(),
            launcher: Launcher::default(),
            assistant: Assistant::default(),
            speech: Speech::default(),
            wakeword: WakeWord::default(),
            tts: Tts::default(),
            ocr: Ocr::default(),
            circle: Circle::default(),
            history: History::default(),
            runtime: Runtime::default(),
            ui: Ui::default(),
            general: General::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// Tastenkürzel.
/// en: Keyboard shortcuts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Die Copilot-Taste startet den Assistenten bzw. die Bildschirmsuche.
    /// Dafür muss die App in den Windows-Einstellungen als Anbieter der Copilot-Taste
    /// ausgewählt sein (Einstellungen › Bluetooth und Geräte › Tastatur).
    /// en: The Copilot key starts the assistant or screen search. The app must be
    /// chosen as the Copilot key provider in Windows (Settings › Bluetooth & devices ›
    /// Keyboard).
    pub copilot_key: bool,
    /// Was beim kurzen Tippen auf die Copilot-Taste passiert.
    /// en: What a short tap on the Copilot key does.
    pub tap_action: KeyAction,
    /// Was beim Gedrückthalten der Copilot-Taste passiert.
    /// en: What holding down the Copilot key does.
    pub hold_action: KeyAction,
    /// Notlösung: Die Copilot-Taste direkt abfangen (Tastatur-Hook), falls die App in
    /// den Windows-Einstellungen nicht als Anbieter auswählbar ist.
    /// en: Workaround: catch the Copilot key directly (keyboard hook) if the app
    /// cannot be chosen as its provider in Windows.
    pub hook_fallback: bool,
    /// Zusätzliches Tastenkürzel, z. B. „Strg+Alt+Leertaste“. Leer = aus.
    /// en: Additional shortcut, for example "Ctrl+Alt+Space". Empty = off.
    pub extra_hotkey: String,
    /// Was das zusätzliche Tastenkürzel startet.
    /// en: What the additional shortcut starts.
    pub extra_hotkey_action: HotkeyAction,
}

/// Launcher: ein Suchfenster für Apps, Dateien und Notizen.
/// en: Launcher: a search window for apps, files and notes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Launcher {
    /// Launcher mit dem Tastenkürzel öffnen.
    /// en: Open the launcher with the shortcut.
    pub enabled: bool,
    /// Tastenkürzel für den Launcher. Ein zweiter Druck schließt ihn wieder.
    /// en: Shortcut for the launcher. Pressing it again closes it.
    pub hotkey: String,
    /// Apps aus dem Startmenü finden.
    /// en: Find apps from the Start menu.
    pub apps: bool,
    /// Dateien und Ordner nach ihrem Namen finden (über die Windows-Suche).
    /// en: Find files and folders by name (through Windows Search).
    pub files: bool,
    /// Notizen nach ihrer Bedeutung finden, in den Ordnern unten.
    /// en: Find notes by their meaning, in the folders below.
    pub notes: bool,
    /// Fotos nach ihrem Inhalt finden, in den Fotoordnern unten.
    /// en: Find photos by what they show, in the photo folders below.
    pub photos: bool,
    /// „Assistent fragen“ als letzten Eintrag anbieten.
    /// en: Offer "Ask the assistant" as the last entry.
    pub ask_assistant: bool,
    /// „Im Web suchen“ als letzten Eintrag anbieten.
    /// en: Offer "Search the web" as the last entry.
    pub web_search: bool,
}

/// The launcher's default shortcut, as Spotlight and PowerToys Run have taught it.
pub const DEFAULT_LAUNCHER_HOTKEY: &str = "Alt+Leertaste";

impl Default for Launcher {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: DEFAULT_LAUNCHER_HOTKEY.into(),
            apps: true,
            files: true,
            notes: true,
            photos: true,
            ask_assistant: true,
            web_search: true,
        }
    }
}

/// Suggested extra hotkeys for keyboards without a Copilot key, best first. The
/// installer takes the first one no other program has registered.
pub const DEFAULT_EXTRA_HOTKEYS: &[&str] = &[
    // The example the settings page has always shown; Windows itself does not use it.
    "Strg+Alt+Leertaste",
    "Strg+Alt+Umschalt+Leertaste",
    "Strg+Alt+C",
];

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            copilot_key: true,
            tap_action: KeyAction::Circle,
            // Holding the key is push-to-talk: the pill sends when the key is released.
            hold_action: KeyAction::Assistant,
            hook_fallback: false,
            extra_hotkey: String::new(),
            extra_hotkey_action: HotkeyAction::LikeCopilot,
        }
    }
}

// The OpenRouter fields stay at the top level of `[assistant]` where older
// files have them; the other services get their own tables.
/// Assistent (Pille).
/// en: Assistant (pill).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Assistant {
    /// KI-Dienst, der die Fragen beantwortet.
    /// en: AI service that answers the questions.
    pub service: AiService,
    /// Sprachmodell bei OpenRouter.
    /// en: Language model on OpenRouter.
    pub model: String,
    /// Modell für Anfragen mit Bildschirmfoto. Leer = das obige Modell, sofern es Bilder versteht.
    /// en: Model for requests with a screenshot. Empty = the model above, if it understands images.
    pub vision_model: String,
    /// Datenschutz-Vorgaben für die Anbieter hinter OpenRouter.
    /// en: Privacy requirements for the providers behind OpenRouter.
    pub provider: ProviderPrivacy,
    /// Ein Dienst mit OpenAI-kompatibler Schnittstelle.
    /// en: A service with an OpenAI-compatible API.
    pub openai: OpenAiCompatible,
    /// Anthropic (Claude).
    /// en: Anthropic (Claude).
    pub anthropic: Anthropic,
    /// Wie lange das Modell nachdenkt. Niedrig antwortet schneller und günstiger.
    /// en: How long the model thinks. Low answers faster and costs less.
    pub reasoning_effort: ReasoningEffort,
    /// Anweisung, die jeder Unterhaltung vorangestellt wird.
    /// en: Instruction placed before every conversation.
    pub system_prompt: String,
    /// Wie der Bildschirm standardmäßig mitgeschickt wird. Jede Freigabe wird trotzdem bestätigt.
    /// en: How the screen is sent by default. Every share is still confirmed.
    pub screen_context: ScreenContext,
    /// Antworten vorlesen. Vorlesen lässt sich jederzeit mit Esc oder dem Lautsprecher-Knopf beenden.
    /// en: Read answers aloud. Reading stops any time with Esc or the speaker button.
    pub read_aloud: ReadAloud,
    /// Erweiterte Metadaten. Unter jeder Antwort auch Anbieter, Tarif und alle Token-Zahlen zeigen.
    /// en: Extended metadata. Also show provider, pricing and all token counts under every answer.
    pub extended_metadata: bool,
}

pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-6";

/// The built-in instruction in each language. A stored prompt equal to either one
/// is the default and follows the language (see [`Assistant::effective_system_prompt`]).
pub const DEFAULT_SYSTEM_PROMPT: Text = Text::new(
    "Du bist ein hilfreicher Assistent auf einem Windows-PC. \
Antworte knapp und auf Deutsch, außer der Nutzer schreibt in einer anderen Sprache. \
Nutze Markdown, wenn es die Antwort übersichtlicher macht.",
    "You are a helpful assistant on a Windows PC. \
Answer concisely and in English unless the user writes in another language. \
Use Markdown when it makes the answer clearer.",
);

impl Default for Assistant {
    fn default() -> Self {
        Self {
            service: AiService::OpenRouter,
            model: DEFAULT_MODEL.into(),
            vision_model: String::new(),
            provider: ProviderPrivacy::default(),
            openai: OpenAiCompatible::default(),
            anthropic: Anthropic::default(),
            reasoning_effort: ReasoningEffort::Low,
            system_prompt: DEFAULT_SYSTEM_PROMPT.get().into(),
            screen_context: ScreenContext::Text,
            read_aloud: ReadAloud::Voice,
            extended_metadata: false,
        }
    }
}

impl Assistant {
    /// The system prompt to send: the built-in one in the current language while the
    /// user has not changed it, otherwise theirs.
    pub fn effective_system_prompt(&self) -> &str {
        let prompt = self.system_prompt.trim();
        if Lang::ALL
            .iter()
            .any(|&l| DEFAULT_SYSTEM_PROMPT.of(l) == prompt)
        {
            DEFAULT_SYSTEM_PROMPT.get()
        } else {
            prompt
        }
    }

    /// Swaps a built-in prompt for the one of `lang`, so the settings show the prompt
    /// that is sent; a prompt of the user's own stays.
    pub fn localize_system_prompt(&mut self, lang: Lang) {
        let prompt = self.system_prompt.trim();
        if Lang::ALL
            .iter()
            .any(|&l| DEFAULT_SYSTEM_PROMPT.of(l) == prompt)
        {
            self.system_prompt = DEFAULT_SYSTEM_PROMPT.of(lang).into();
        }
    }

    /// Model of the active service.
    pub fn chat_model(&self) -> &str {
        match self.service {
            AiService::OpenRouter => self.model.trim(),
            AiService::OpenAi => self.openai.model.trim(),
            AiService::Anthropic => self.anthropic.model.trim(),
        }
    }

    /// Image model of the active service as entered; empty = the chat model.
    pub fn vision_model(&self) -> &str {
        match self.service {
            AiService::OpenRouter => self.vision_model.trim(),
            AiService::OpenAi => self.openai.vision_model.trim(),
            AiService::Anthropic => self.anthropic.vision_model.trim(),
        }
    }

    /// Model for requests that carry an image.
    pub fn effective_vision_model(&self) -> &str {
        match self.vision_model() {
            "" => self.chat_model(),
            vision => vision,
        }
    }

    /// Prices the user entered for the active service; OpenRouter reports
    /// its own.
    pub fn user_prices(&self) -> Option<&Prices> {
        match self.service {
            AiService::OpenRouter => None,
            AiService::OpenAi => Some(&self.openai.prices),
            AiService::Anthropic => Some(&self.anthropic.prices),
        }
    }
}

/// Ein Dienst mit OpenAI-kompatibler Schnittstelle (OpenAI, Mistral, Groq, Gemini, LM Studio, Ollama …).
/// en: A service with an OpenAI-compatible API (OpenAI, Mistral, Groq, Gemini, LM Studio, Ollama …).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenAiCompatible {
    /// Adresse der Schnittstelle.
    /// en: API address.
    pub base_url: String,
    /// Sprachmodell beim Dienst.
    /// en: Language model of the service.
    pub model: String,
    /// Modell für Anfragen mit Bildschirmfoto. Leer = das obige Modell.
    /// en: Model for requests with a screenshot. Empty = the model above.
    pub vision_model: String,
    /// Eigene Preisangaben, um Kosten zu schätzen.
    /// en: Your own prices, to estimate costs.
    pub prices: Prices,
}

impl Default for OpenAiCompatible {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            model: String::new(),
            vision_model: String::new(),
            prices: Prices::default(),
        }
    }
}

/// Anthropic (Claude).
/// en: Anthropic (Claude).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Anthropic {
    /// Sprachmodell bei Anthropic.
    /// en: Language model on Anthropic.
    pub model: String,
    /// Modell für Anfragen mit Bildschirmfoto. Leer = das obige Modell.
    /// en: Model for requests with a screenshot. Empty = the model above.
    pub vision_model: String,
    /// Eigene Preisangaben, um Kosten zu schätzen.
    /// en: Your own prices, to estimate costs.
    pub prices: Prices,
}

impl Default for Anthropic {
    fn default() -> Self {
        Self {
            model: DEFAULT_ANTHROPIC_MODEL.into(),
            vision_model: String::new(),
            prices: Prices::default(),
        }
    }
}

// Text rather than numbers: empty means "unknown", and both "0,27" and
// "0.27" are accepted. Never pre-filled, so no price goes stale unnoticed.
/// Eigene Preisangaben in US-Dollar je 1 Mio. Tokens. Leer = unbekannt.
/// en: Your own prices in US dollars per 1M tokens. Empty = unknown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prices {
    /// Preis für Eingabe-Tokens.
    /// en: Price of input tokens.
    pub input: String,
    /// Preis für Ausgabe-Tokens.
    /// en: Price of output tokens.
    pub output: String,
    /// Preis für Eingabe-Tokens aus dem Cache. Leer = wie Eingabe.
    /// en: Price of cached input tokens. Empty = same as input.
    pub cached_input: String,
}

impl Prices {
    /// Input, output and cached-input price; `None` unless input and output
    /// are both given.
    pub fn parsed(&self) -> Option<(f64, f64, Option<f64>)> {
        Some((
            parse_price(&self.input)?,
            parse_price(&self.output)?,
            parse_price(&self.cached_input),
        ))
    }
}

/// A non-negative decimal with comma or point, e.g. "0,27".
pub fn parse_price(text: &str) -> Option<f64> {
    let v: f64 = text.trim().replace(',', ".").parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// Datenschutz-Vorgaben für OpenRouter.
/// en: Privacy requirements for OpenRouter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderPrivacy {
    /// Nur Anbieter verwenden, die Anfragen nicht speichern oder zum Training nutzen.
    /// en: Only use providers that neither store requests nor train on them.
    pub data_collection: DataCollection,
    /// Nur Anbieter mit „Zero Data Retention“ verwenden. Schränkt die Auswahl stark ein.
    /// en: Only use providers with zero data retention. Narrows the choice a lot.
    pub zdr: bool,
}

impl Default for ProviderPrivacy {
    fn default() -> Self {
        Self {
            data_collection: DataCollection::Deny,
            zdr: false,
        }
    }
}

/// Spracherkennung (läuft lokal).
/// en: Speech recognition (runs locally).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Speech {
    /// Erkennungsmodell. Parakeet ist genauer und schneller, Whisper braucht weniger Arbeitsspeicher.
    /// en: Recognition model. Parakeet is more accurate and faster, Whisper needs less memory.
    pub engine: SpeechEngineKind,
    /// Sprache der Eingabe (ISO-Code, z. B. „de“), nur für Whisper; Parakeet erkennt sie selbst. Leer = automatisch erkennen.
    /// en: Spoken language (ISO code, such as "en"), for Whisper only; Parakeet detects it by itself. Empty = detect automatically.
    pub language: String,
    /// Nach so viel Stille (ms) wird ein Satz abgeschlossen und erkannt.
    /// en: After this much silence (ms), a sentence is closed and recognized.
    pub silence_ms: u32,
    /// Nach so viel Stille (ms) wird die Frage an die KI geschickt.
    /// en: After this much silence (ms), the question is sent to the AI.
    pub send_after_ms: u32,
}

impl Default for Speech {
    fn default() -> Self {
        Self {
            engine: SpeechEngineKind::Parakeet,
            language: "de".into(),
            silence_ms: 600,
            send_after_ms: 1200,
        }
    }
}

/// Weckwort: der Assistent öffnet sich, wenn du eines deiner Weckwörter sagst. Er hört
/// darauf wie jedes andere Programm, mit deiner Zustimmung in der Laufzeit-Verwaltung.
/// en: Wake word: the assistant opens when you say one of your wake words. It listens for
/// it like any other program, with your consent in the runtime manager.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeWord {
    /// Auf das Weckwort hören. Das Mikrofon ist dann dauerhaft offen (die Aufnahme bleibt auf dem Rechner und wird nicht gespeichert).
    /// en: Listen for the wake word. The microphone then stays open (the audio stays on this PC and is not stored).
    pub enabled: bool,
    /// Kennung des Weckworts in der Laufzeit, auf das der Assistent hört.
    /// en: Id of the wake word in the runtime that the assistant listens for.
    pub phrase_id: String,
    /// Das Weckwort, wie du es aufgenommen hast, z. B. „Hey Pille“.
    /// en: The wake word as you recorded it, such as "Hey Pille".
    pub phrase: String,
    /// Nur zuhören, solange der Rechner am Netzteil hängt.
    /// en: Only listen while the PC is plugged in.
    pub only_on_ac: bool,
}

/// Sprachausgabe (läuft lokal, mit eigenen Stimmen oder denen von Windows).
/// en: Speech output (runs locally, with its own voices or the Windows ones).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tts {
    /// Stimme für deutsche Texte. Leer = Standardstimme.
    /// en: Voice for German text. Empty = default voice.
    pub voice_de: String,
    /// Stimme für englische Texte. Leer = Standardstimme.
    /// en: Voice for English text. Empty = default voice.
    pub voice_en: String,
    /// Sprechtempo in Prozent. 100 = normal.
    /// en: Speaking rate in percent. 100 = normal.
    pub rate: u32,
}

impl Default for Tts {
    fn default() -> Self {
        Self {
            voice_de: String::new(),
            voice_en: String::new(),
            rate: 100,
        }
    }
}

impl Tts {
    pub const MIN_RATE: u32 = 50;
    pub const MAX_RATE: u32 = 200;

    /// The rate as a factor of the voice's normal speed.
    pub fn rate_factor(&self) -> f32 {
        self.rate.clamp(Self::MIN_RATE, Self::MAX_RATE) as f32 / 100.0
    }

    /// The chosen voice id for a language; `None` = the default voice.
    pub fn voice(&self, lang: Lang) -> Option<&str> {
        let v = match lang {
            Lang::De => self.voice_de.trim(),
            Lang::En => self.voice_en.trim(),
        };
        (!v.is_empty()).then_some(v)
    }
}

/// Texterkennung (läuft lokal).
/// en: Text recognition (runs locally).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ocr {
    /// Texterkennungs-Engine.
    /// en: Text recognition engine.
    pub engine: OcrEngineKind,
    /// Zeichenvorrat. „Lateinisch“ ist schneller und macht weniger Fehler bei deutschen Texten.
    /// en: Character set. "Latin" is faster and makes fewer mistakes in European languages.
    pub charset: Charset,
}

impl Default for Ocr {
    fn default() -> Self {
        Self {
            engine: OcrEngineKind::Paddle,
            charset: Charset::Latin,
        }
    }
}

/// Bildschirmsuche.
/// en: Screen search.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Circle {
    /// Wie der Ausschnitt an Google Lens übergeben wird.
    /// en: How the selection is handed to Google Lens.
    pub lens_handoff: LensHandoff,
}

impl Default for Circle {
    fn default() -> Self {
        Self {
            lens_handoff: LensHandoff::File,
        }
    }
}

/// Verlauf.
/// en: History.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    /// Unterhaltungen speichern.
    /// en: Save conversations.
    pub enabled: bool,
    /// Bildschirmfotos und Ausschnitte im Verlauf mitspeichern (braucht Speicherplatz).
    /// en: Keep screenshots and selections in the history (takes disk space).
    pub store_screenshots: bool,
    /// Einträge nach so vielen Tagen löschen. 0 = nie.
    /// en: Delete entries after this many days. 0 = never.
    pub retention_days: u32,
}

impl Default for History {
    fn default() -> Self {
        Self {
            enabled: true,
            store_screenshots: false,
            retention_days: 90,
        }
    }
}

/// Lokale KI-Laufzeit: Module, die andere Programme nutzen können.
/// en: Local AI runtime: modules other programs can use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Runtime {
    /// Sprachen, die die Modelle sprechen und verstehen sollen (ISO-Codes wie „de“). Für jede gibt es die passenden Stimmen zum Herunterladen.
    /// en: Languages the models should speak and understand (ISO codes such as "en"). Each comes with matching voices to download.
    pub languages: Vec<String>,
    /// Modul Texterkennung.
    /// en: Text recognition module.
    pub ocr: RuntimeOcr,
    /// Modul Spracherkennung.
    /// en: Speech recognition module.
    pub stt: RuntimeStt,
    /// Modul Einbettungen.
    /// en: Embeddings module.
    pub embed: RuntimeEmbed,
    /// Modul Semantische Suche.
    /// en: Semantic search module.
    pub index: RuntimeIndex,
    /// Modul Sprachausgabe.
    /// en: Speech output module.
    pub tts: RuntimeTts,
    /// Modul Weckwort.
    /// en: Wake word module.
    pub wakeword: RuntimeWakeword,
    /// Modul Fotosuche.
    /// en: Photo search module.
    pub photos: RuntimePhotos,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            // Answers switch between the two; each needs its own voices.
            languages: vec!["de".into(), "en".into()],
            ocr: RuntimeOcr::default(),
            stt: RuntimeStt::default(),
            embed: RuntimeEmbed::default(),
            index: RuntimeIndex::default(),
            tts: RuntimeTts::default(),
            wakeword: RuntimeWakeword::default(),
            photos: RuntimePhotos::default(),
        }
    }
}

impl Runtime {
    /// Whether the user chose language `code` (ISO 639-1).
    pub fn speaks(&self, code: &str) -> bool {
        self.languages.iter().any(|l| l.trim().eq_ignore_ascii_case(code))
    }
}

// One table per module (`[runtime.ocr]`, `[runtime.stt]`), so modules switch
// on and off independently and later modules (embeddings, wake word) add a table
// of their own. Separate types because the defaults differ per module.
/// Modul Texterkennung.
/// en: Text recognition module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeOcr {
    /// Andere Programme dürfen die Texterkennung nutzen.
    /// en: Other programs may use text recognition.
    pub enabled: bool,
    /// Das Modell wird nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    /// en: The model is removed from memory after this many seconds without a request.
    pub idle_s: u32,
}

/// Modul Spracherkennung.
/// en: Speech recognition module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeStt {
    /// Andere Programme dürfen die Spracherkennung nutzen.
    /// en: Other programs may use speech recognition.
    pub enabled: bool,
    /// Das Modell wird nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    /// en: The model is removed from memory after this many seconds without a request.
    pub idle_s: u32,
}

/// Modul Sprachausgabe.
/// en: Speech output module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeTts {
    /// Andere Programme dürfen Texte vorlesen lassen.
    /// en: Other programs may have text read aloud.
    pub enabled: bool,
    /// Die Sprachausgabe wird nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    /// en: Speech output is removed from memory after this many seconds without a request.
    pub idle_s: u32,
}

/// Modul Weckwort.
/// en: Wake word module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeWakeword {
    /// Programme dürfen auf ein Weckwort hören lassen, das du für sie aufgenommen hast.
    /// en: Programs may listen for a wake word you recorded for them.
    pub enabled: bool,
    /// Die Modelle werden so viele Sekunden, nachdem das letzte Programm aufgehört hat zuzuhören, aus dem Arbeitsspeicher entfernt.
    /// en: The models are removed from memory this many seconds after the last program stopped listening.
    pub idle_s: u32,
}

impl Default for RuntimeWakeword {
    fn default() -> Self {
        // ~5 MB of models that load in ~0.2 s; while a program listens they stay anyway.
        Self {
            enabled: true,
            idle_s: 30,
        }
    }
}

/// Modul Fotosuche.
/// en: Photo search module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimePhotos {
    /// Andere Programme dürfen Fotos in Ordnern, die du ihnen freigibst, nach ihrem Inhalt durchsuchen lassen.
    /// en: Other programs may search photos in folders you share with them by what they show.
    pub enabled: bool,
    /// Das Modell wird nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    /// en: The model is removed from memory after this many seconds without a request.
    pub idle_s: u32,
}

impl Default for RuntimePhotos {
    fn default() -> Self {
        // The text tower takes ~1.6 s and ~300 MB; a search session asks again within minutes.
        Self {
            enabled: true,
            idle_s: 180,
        }
    }
}

impl Default for RuntimeTts {
    fn default() -> Self {
        // Windows' voices load in ~0.1 s and take ~20 MB.
        Self {
            enabled: true,
            idle_s: 30,
        }
    }
}

impl Default for RuntimeOcr {
    fn default() -> Self {
        // Loads in ~0.2 s, so it may go soon.
        Self {
            enabled: true,
            idle_s: 60,
        }
    }
}

impl Default for RuntimeStt {
    fn default() -> Self {
        // Parakeet takes 1-1.5 s and ~0.8 GB; a dictation app tends to call again
        // within minutes.
        Self {
            enabled: true,
            idle_s: 120,
        }
    }
}

/// Modul Einbettungen.
/// en: Embeddings module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeEmbed {
    /// Andere Programme dürfen Texte in Vektoren umwandeln lassen, die Grundlage der semantischen Suche.
    /// en: Other programs may have texts turned into vectors, the basis of semantic search.
    pub enabled: bool,
    /// Einbettungsmodell. EmbeddingGemma findet mehr, auch über Sprachgrenzen hinweg; multilingual-e5
    /// braucht viel weniger Rechenzeit. Ein Wechsel baut die Suchindizes neu auf.
    /// en: Embedding model. EmbeddingGemma finds more, also across languages; multilingual-e5 needs
    /// much less computing time. Switching rebuilds the search indexes.
    pub model: EmbedModelKind,
    /// Das Modell wird nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    /// en: The model is removed from memory after this many seconds without a request.
    pub idle_s: u32,
}

/// Modul Semantische Suche.
/// en: Semantic search module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeIndex {
    /// Andere Programme dürfen Ordner, die du ihnen freigibst, nach Bedeutung durchsuchen lassen.
    /// en: Other programs may search folders you share with them by meaning.
    pub enabled: bool,
    /// Die Suchdaten werden nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    /// en: The search data is removed from memory after this many seconds without a request.
    pub idle_s: u32,
    /// Einlesen neuer Notizen und Fotos. Sparsam rechnet mit zwei Threads im Energiesparmodus von
    /// Windows, der Rechner bleibt kühl und leise; schnell nutzt alle Kerne bis auf zwei, etwa viermal
    /// so schnell, für Notizen mit bis zu 1 GB mehr Arbeitsspeicher. Beides nur am Netzteil.
    /// en: Reading new notes and photos. Economical computes on two threads in Windows' efficiency
    /// mode and keeps the computer cool and quiet; fast uses all cores but two, about four times as
    /// fast, with up to 1 GB more memory for notes. Both only while plugged in.
    pub speed: IndexSpeed,
}

impl Default for RuntimeEmbed {
    fn default() -> Self {
        // Gemma takes ~1.5 s to load; a search session asks again within minutes.
        Self {
            enabled: true,
            model: EmbedModelKind::Gemma,
            idle_s: 180,
        }
    }
}

impl Default for RuntimeIndex {
    fn default() -> Self {
        // Only the vectors of the searched folders (a few MB); reloading them takes milliseconds.
        Self {
            enabled: true,
            idle_s: 300,
            speed: IndexSpeed::Eco,
        }
    }
}

/// Darstellung.
/// en: Appearance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    /// Farbschema.
    /// en: Color scheme.
    pub theme: Theme,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            theme: Theme::System,
        }
    }
}

/// Allgemein.
/// en: General.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Sprache der App.
    /// en: Language of the app.
    pub language: UiLanguage,
    /// Mit Windows starten.
    /// en: Start with Windows.
    pub autostart: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            language: UiLanguage::Auto,
            autostart: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Choices
// ---------------------------------------------------------------------------

/// Declares a settings enum with its TOML spelling and its label in both languages
/// (a [`Text`]), so the client app can build a dropdown from `ALL` without its own
/// mapping table. Register new choices in [`choice_options`].
macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $toml:literal / $label:expr),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $toml)] $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// TOML value and label of every variant, in declaration order.
            pub const OPTIONS: &'static [(&'static str, Text)] = &[$(($toml, $label)),+];

            /// Value as written in the TOML file.
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $toml),+ }
            }

            /// Label for the settings UI in both languages.
            pub fn text(self) -> Text {
                match self { $($name::$variant => $label),+ }
            }

            /// Label for the settings UI in the current language.
            pub fn label(self) -> &'static str {
                self.text().get()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.label())
            }
        }
    };
}

/// TOML values and labels of the choice enum named `name` (its type name).
pub fn choice_options(name: &str) -> Option<&'static [(&'static str, Text)]> {
    Some(match name {
        "KeyAction" => KeyAction::OPTIONS,
        "AiService" => AiService::OPTIONS,
        "HotkeyAction" => HotkeyAction::OPTIONS,
        "ReasoningEffort" => ReasoningEffort::OPTIONS,
        "ScreenContext" => ScreenContext::OPTIONS,
        "DataCollection" => DataCollection::OPTIONS,
        "SpeechEngineKind" => SpeechEngineKind::OPTIONS,
        "OcrEngineKind" => OcrEngineKind::OPTIONS,
        "Charset" => Charset::OPTIONS,
        "EmbedModelKind" => EmbedModelKind::OPTIONS,
        "LensHandoff" => LensHandoff::OPTIONS,
        "Theme" => Theme::OPTIONS,
        "UiLanguage" => UiLanguage::OPTIONS,
        "ReadAloud" => ReadAloud::OPTIONS,
        "WakeSensitivity" => WakeSensitivity::OPTIONS,
        "IndexSpeed" => IndexSpeed::OPTIONS,
        _ => return None,
    })
}

const NOTHING: Text = Text::new("Nichts", "Nothing");

choice!(
    /// What a key does.
    KeyAction {
        Assistant = "assistant" / crate::app::ASSISTANT,
        Circle = "circle" / crate::app::SCREEN_SEARCH,
        None = "none" / NOTHING,
    }
);

choice!(
    /// AI service of the assistant.
    AiService {
        OpenRouter = "openrouter" / Text::new("OpenRouter", "OpenRouter"),
        OpenAi = "openai" / Text::new("OpenAI-kompatibel", "OpenAI-compatible"),
        Anthropic = "anthropic" / Text::new("Anthropic", "Anthropic"),
    }
);

choice!(
    /// What the extra shortcut does. Tapping and holding are told apart, so the assistant
    /// listens while the shortcut is held even without a Copilot key.
    HotkeyAction {
        LikeCopilot = "copilot" / Text::new(
            "Wie die Copilot-Taste (tippen oder halten)",
            "Like the Copilot key (tap or hold)",
        ),
        Assistant = "assistant" / crate::app::ASSISTANT,
        Circle = "circle" / crate::app::SCREEN_SEARCH,
        None = "none" / NOTHING,
    }
);

choice!(
    /// How much the model reasons.
    ReasoningEffort {
        None = "none" / Text::new("Aus", "Off"),
        Minimal = "minimal" / Text::new("Minimal", "Minimal"),
        Low = "low" / Text::new("Niedrig", "Low"),
        Medium = "medium" / Text::new("Mittel", "Medium"),
        High = "high" / Text::new("Hoch", "High"),
        XHigh = "xhigh" / Text::new("Sehr hoch", "Very high"),
    }
);

choice!(
    /// How the screen goes to the assistant.
    ScreenContext {
        Text = "text" / Text::new("Als Text (lokal erkannt)", "As text (recognized locally)"),
        Image = "image" / Text::new("Als Bild", "As image"),
        Ask = "ask" / Text::new("Jedes Mal fragen", "Ask every time"),
    }
);

choice!(
    /// Whether providers may store requests.
    DataCollection {
        Deny = "deny" / Text::new("Nicht erlauben", "Don't allow"),
        Allow = "allow" / Text::new("Erlauben", "Allow"),
    }
);

choice!(
    /// Speech recognition model.
    SpeechEngineKind {
        Parakeet = "parakeet" / Text::new("Parakeet (genauer)", "Parakeet (more accurate)"),
        Whisper = "whisper" / Text::new("Whisper (sparsamer)", "Whisper (uses less memory)"),
    }
);

choice!(
    /// Text recognition engine.
    OcrEngineKind {
        Paddle = "paddle" / Text::new("PaddleOCR", "PaddleOCR"),
        Windows = "windows" / Text::new("Windows-Texterkennung", "Windows text recognition"),
    }
);

choice!(
    /// Character set of the text recognition.
    Charset {
        Latin = "latin" / Text::new("Lateinisch", "Latin"),
        Full = "full" / Text::new("Alle Zeichen", "All characters"),
    }
);

choice!(
    /// Embedding model of the semantic search.
    EmbedModelKind {
        Gemma = "gemma" / Text::new("EmbeddingGemma 300M (genauer)", "EmbeddingGemma 300M (more accurate)"),
        E5 = "e5" / Text::new("multilingual-e5-small (schneller)", "multilingual-e5-small (faster)"),
    }
);

choice!(
    /// How fast the runtime reads new notes and photos into its indexes.
    IndexSpeed {
        Eco = "eco" / Text::new("Sparsam (Standard)", "Economical (default)"),
        Fast = "fast" / Text::new("Schnell", "Fast"),
    }
);

choice!(
    /// Handoff to Google Lens.
    LensHandoff {
        File = "file" / Text::new("Lokale Datei im Browser", "Local file in the browser"),
        Server = "server" / Text::new("Lokaler Server", "Local server"),
    }
);

choice!(
    /// How easily a wake word triggers; each phrase has its own (kept by the runtime).
    WakeSensitivity {
        Sensitive = "sensitive" / Text::new("Empfindlich", "Sensitive"),
        Normal = "normal" / Text::new("Normal", "Normal"),
        Strict = "strict" / Text::new("Streng", "Strict"),
    }
);

choice!(
    /// When the assistant reads its answers aloud.
    ReadAloud {
        Off = "off" / Text::new("Nie", "Never"),
        Voice = "voice" / Text::new(
            "Wenn die Frage gesprochen wurde",
            "When the question was spoken",
        ),
        Always = "always" / Text::new("Immer", "Always"),
    }
);

const SAME_AS_WINDOWS: Text = Text::new("Wie Windows", "Use system setting");

choice!(
    /// Color scheme.
    Theme {
        System = "system" / SAME_AS_WINDOWS,
        Light = "light" / Text::new("Hell", "Light"),
        Dark = "dark" / Text::new("Dunkel", "Dark"),
    }
);

choice!(
    /// Language of the user interface. Language names are in their own language, so a
    /// user who cannot read the current one finds the way back.
    UiLanguage {
        Auto = "auto" / SAME_AS_WINDOWS,
        De = "de" / Text::new("Deutsch", "Deutsch"),
        En = "en" / Text::new("English", "English"),
    }
);

// ---------------------------------------------------------------------------
// Loading and saving
// ---------------------------------------------------------------------------

/// A value that could not be read and was replaced by its default.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigProblem {
    /// Dotted key, e.g. `hotkeys.tap_action`; empty for file-level problems.
    pub key: String,
    pub message: String,
}

impl fmt::Display for ConfigProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.key.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.key, self.message)
        }
    }
}

/// Result of [`Config::load`]: always a usable config, plus what went wrong.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub config: Config,
    pub path: PathBuf,
    /// The file did not exist; `config` is the defaults.
    pub missing: bool,
    pub problems: Vec<ConfigProblem>,
}

impl Config {
    /// Loads the user's config file.
    pub fn load() -> Loaded {
        Self::load_from(&crate::paths::config_file())
    }

    pub fn load_from(path: &Path) -> Loaded {
        let (config, missing, problems) = match crate::files::read_to_string(path) {
            Ok(text) => {
                let (config, problems) = Self::from_toml(&text);
                (config, false, problems)
            }
            // A file that is not there is outside every root (a root is only
            // registered for what exists): missing, not a problem.
            Err(e) if e.is_not_found() || crate::files::probe(path).is_none() => {
                (Config::default(), true, Vec::new())
            }
            Err(e) => (
                Config::default(),
                false,
                vec![ConfigProblem {
                    key: String::new(),
                    message: tr!("Datei nicht lesbar: {e}", "File cannot be read: {e}", e = e),
                }],
            ),
        };
        Loaded {
            config,
            path: path.to_path_buf(),
            missing,
            problems,
        }
    }

    /// Parses TOML leniently; see the module docs.
    pub fn from_toml(text: &str) -> (Config, Vec<ConfigProblem>) {
        let mut problems = Vec::new();
        let mut table: toml::Table = match text.parse() {
            Ok(t) => t,
            Err(e) => {
                problems.push(ConfigProblem {
                    key: String::new(),
                    message: tr!(
                        "Ungültiges TOML, Standardwerte werden verwendet: {e}",
                        "Invalid TOML, using the defaults: {e}",
                        e = e
                    ),
                });
                return (Config::default(), problems);
            }
        };

        let version = match table.get("schema_version") {
            None => SCHEMA_VERSION,
            Some(v) => match v.as_integer().and_then(|n| u32::try_from(n).ok()) {
                Some(n) => n,
                None => {
                    problems.push(problem(
                        "schema_version",
                        tr!("keine gültige Zahl", "not a valid number"),
                    ));
                    SCHEMA_VERSION
                }
            },
        };
        migrate(&mut table, version);

        let config = Config {
            schema_version: SCHEMA_VERSION,
            hotkeys: section(&table, "hotkeys", &mut problems),
            launcher: section(&table, "launcher", &mut problems),
            assistant: section(&table, "assistant", &mut problems),
            speech: section(&table, "speech", &mut problems),
            wakeword: section(&table, "wakeword", &mut problems),
            tts: section(&table, "tts", &mut problems),
            ocr: section(&table, "ocr", &mut problems),
            circle: section(&table, "circle", &mut problems),
            history: section(&table, "history", &mut problems),
            runtime: section(&table, "runtime", &mut problems),
            ui: section(&table, "ui", &mut problems),
            general: section(&table, "general", &mut problems),
        };
        (config, problems)
    }

    pub fn to_toml(&self) -> String {
        let body = toml::to_string_pretty(self).expect("config always serializes");
        let header = tr!(
            "# Einstellungen von {name}. Am einfachsten über die App ändern;\n\
             # unbekannte oder ungültige Werte werden ignoriert.",
            "# Settings of {name}. Easiest to change in the app;\n\
             # unknown or invalid values are ignored.",
            name = crate::app::DISPLAY_NAME
        );
        format!("{header}\n\n{body}")
    }

    /// Saves to the user's config file.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&crate::paths::config_file())
    }

    /// Writes atomically ([`crate::files::write`]), so a crash or a concurrent reader
    /// never sees a half-written file.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            crate::files::create_dirs(dir)?;
        }
        Ok(crate::files::write(path, self.to_toml())?)
    }
}

fn problem(key: &str, message: impl Into<String>) -> ConfigProblem {
    ConfigProblem {
        key: key.into(),
        message: message.into(),
    }
}

/// Upgrades a file written by an older schema in place. Version 1 is the first.
fn migrate(_table: &mut toml::Table, _from: u32) {}

/// Reads one section. If it does not deserialize as a whole, keys are applied one
/// by one on top of the defaults, so a single bad value does not reset its neighbours.
fn section<T>(table: &toml::Table, name: &str, problems: &mut Vec<ConfigProblem>) -> T
where
    T: Default + Serialize + DeserializeOwned,
{
    let Some(value) = table.get(name) else {
        return T::default();
    };
    if let Ok(parsed) = value.clone().try_into::<T>() {
        return parsed;
    }
    let toml::Value::Table(user) = value else {
        problems.push(problem(
            name,
            tr!("muss ein Abschnitt sein", "must be a section"),
        ));
        return T::default();
    };
    let mut merged = match toml::Value::try_from(T::default()) {
        Ok(toml::Value::Table(t)) => t,
        _ => return T::default(),
    };
    for (key, v) in user {
        let mut trial = merged.clone();
        trial.insert(key.clone(), v.clone());
        match toml::Value::Table(trial.clone()).try_into::<T>() {
            Ok(_) => merged = trial,
            Err(e) => problems.push(problem(
                &format!("{name}.{key}"),
                first_line(&e.to_string()),
            )),
        }
    }
    toml::Value::Table(merged).try_into().unwrap_or_default()
}

fn first_line(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(s)
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::files::{self, TestDir};

    #[test]
    fn defaults_match_the_plan() {
        let c = Config::default();
        assert_eq!(c.schema_version, SCHEMA_VERSION);
        assert!(c.hotkeys.copilot_key);
        assert_eq!(c.hotkeys.tap_action, KeyAction::Circle);
        assert_eq!(c.hotkeys.hold_action, KeyAction::Assistant);
        assert!(!c.hotkeys.hook_fallback);
        assert_eq!(c.hotkeys.extra_hotkey_action, HotkeyAction::LikeCopilot);
        assert_eq!(c.assistant.model, "deepseek/deepseek-v4.1-flash");
        assert_eq!(c.assistant.reasoning_effort, ReasoningEffort::Low);
        assert_eq!(c.assistant.provider.data_collection, DataCollection::Deny);
        assert!(!c.assistant.provider.zdr);
        assert_eq!(c.speech.engine, SpeechEngineKind::Parakeet);
        assert_eq!((c.speech.silence_ms, c.speech.send_after_ms), (600, 1200));
        assert_eq!(c.ocr.engine, OcrEngineKind::Paddle);
        assert_eq!(c.ocr.charset, Charset::Latin);
        assert_eq!(c.circle.lens_handoff, LensHandoff::File);
        assert!(c.history.enabled && !c.history.store_screenshots);
        assert_eq!(c.ui.theme, Theme::System);
        assert!(!c.general.autostart);
        assert_eq!(c.general.language, UiLanguage::Auto);
        assert!(c.runtime.ocr.enabled && c.runtime.stt.enabled);
        assert_eq!((c.runtime.ocr.idle_s, c.runtime.stt.idle_s), (60, 120));
        assert!(c.runtime.embed.enabled && c.runtime.index.enabled);
        assert_eq!(c.runtime.embed.model, EmbedModelKind::Gemma);
        assert_eq!((c.runtime.embed.idle_s, c.runtime.index.idle_s), (180, 300));
        assert_eq!(c.assistant.read_aloud, ReadAloud::Voice);
        assert_eq!((c.tts.rate, c.tts.voice(Lang::De)), (100, None));
        assert!(c.runtime.tts.enabled);
        assert_eq!(c.runtime.tts.idle_s, 30);
        assert!(c.runtime.photos.enabled && c.launcher.photos);
        assert_eq!(c.runtime.photos.idle_s, 180);
    }

    #[test]
    fn read_aloud_settings_are_read() {
        let (c, problems) = Config::from_toml(
            "[assistant]\nread_aloud = \"always\"\n[tts]\nvoice_en = \" onecore:en-US:Zira \"\nrate = 500\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.assistant.read_aloud, ReadAloud::Always);
        assert_eq!(c.tts.voice(Lang::En), Some("onecore:en-US:Zira"));
        assert_eq!(c.tts.voice(Lang::De), None);
        assert_eq!(c.tts.rate_factor(), 2.0, "clamped");
    }

    #[test]
    fn round_trips_through_toml() {
        let mut c = Config::default();
        c.hotkeys.extra_hotkey = "Strg+Alt+Leertaste".into();
        c.assistant.vision_model = "some/vision".into();
        c.assistant.service = AiService::OpenAi;
        c.assistant.openai.base_url = "http://localhost:1234/v1".into();
        c.assistant.openai.prices.input = "0,5".into();
        c.assistant.extended_metadata = true;
        c.assistant.system_prompt = "Zeile 1\n\"Zitat\" und Umlaute äöü".into();
        c.speech.engine = SpeechEngineKind::Whisper;
        c.runtime.embed.model = EmbedModelKind::E5;
        c.ui.theme = Theme::Dark;
        let (back, problems) = Config::from_toml(&c.to_toml());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(back, c);
    }

    #[test]
    fn saved_file_is_human_readable() {
        let text = Config::default().to_toml();
        assert!(text.starts_with("# Einstellungen von Emberwick"));
        for header in [
            "[hotkeys]",
            "[assistant]",
            "[assistant.provider]",
            "[assistant.openai]",
            "[assistant.anthropic.prices]",
            "[speech]",
            "[runtime.ocr]",
            "[runtime.stt]",
            "[runtime.embed]",
            "[runtime.index]",
            "[runtime.photos]",
            "[general]",
        ] {
            assert!(text.contains(header), "{header} missing");
        }
        assert!(text.contains("tap_action = \"circle\""));
    }

    #[test]
    fn missing_keys_and_sections_get_defaults() {
        let (c, problems) = Config::from_toml("[speech]\nsilence_ms = 800\n");
        assert!(problems.is_empty());
        assert_eq!(c.runtime.index.speed, IndexSpeed::Eco);
        assert_eq!(c.speech.silence_ms, 800);
        assert_eq!(c.speech.send_after_ms, 1200);
        assert_eq!(c.assistant, Assistant::default());
    }

    #[test]
    fn runtime_modules_keep_their_own_defaults() {
        let (c, problems) = Config::from_toml("[runtime.stt]\nenabled = false\n");
        assert!(problems.is_empty(), "{problems:?}");
        assert!(c.runtime.ocr.enabled && !c.runtime.stt.enabled);
        assert_eq!((c.runtime.ocr.idle_s, c.runtime.stt.idle_s), (60, 120));
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let text =
            "future_top = 1\n[ui]\ntheme = \"dark\"\nfuture_key = true\n[future_section]\nx = 1\n";
        let (c, problems) = Config::from_toml(text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.ui.theme, Theme::Dark);
    }

    #[test]
    fn a_bad_value_only_resets_itself() {
        let text = "[hotkeys]\ntap_action = \"explode\"\nhold_action = \"none\"\nhook_fallback = true\n\
                    [speech]\nsilence_ms = \"lang\"\nsend_after_ms = 2000\n";
        let (c, problems) = Config::from_toml(text);
        assert_eq!(c.hotkeys.tap_action, KeyAction::Circle);
        assert_eq!(c.hotkeys.hold_action, KeyAction::None);
        assert!(c.hotkeys.hook_fallback);
        assert_eq!(c.speech.silence_ms, 600);
        assert_eq!(c.speech.send_after_ms, 2000);
        let keys: Vec<_> = problems.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["hotkeys.tap_action", "speech.silence_ms"]);
    }

    #[test]
    fn broken_syntax_gives_defaults_and_a_problem() {
        let (c, problems) = Config::from_toml("[ui\ntheme = ");
        assert_eq!(c, Config::default());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].key.is_empty());
    }

    #[test]
    fn section_of_wrong_type_is_reported() {
        let (c, problems) = Config::from_toml("ui = 5\n");
        assert_eq!(c.ui, Ui::default());
        assert_eq!(problems[0].key, "ui");
    }

    #[test]
    fn missing_file_is_not_a_problem() {
        let dir = TestDir::new("config-missing");
        let loaded = Config::load_from(&dir.join("nope.toml"));
        assert!(loaded.missing);
        assert!(loaded.problems.is_empty());
        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn save_is_atomic_and_loadable() {
        let dir = TestDir::new("config-save");
        let path = dir.join("sub").join("config.toml");
        let mut c = Config::default();
        c.history.retention_days = 7;
        c.save_to(&path).unwrap();
        c.history.retention_days = 8;
        c.save_to(&path).unwrap();
        let names: Vec<String> = files::list_dir(dir.join("sub"))
            .unwrap()
            .into_iter()
            .map(|e| e.name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["config.toml"], "no temporary file is left");
        let loaded = Config::load_from(&path);
        assert!(!loaded.missing && loaded.problems.is_empty());
        assert_eq!(loaded.config.history.retention_days, 8);
    }

    #[test]
    fn a_file_outside_the_roots_is_a_problem_not_a_crash() {
        files::init_for_tests();
        let loaded = Config::load_from(Path::new(r"C:\Windows\win.ini"));
        assert!(!loaded.missing);
        assert_eq!(loaded.problems.len(), 1, "{:?}", loaded.problems);
        // One that does not exist is simply missing, wherever it is.
        let loaded = Config::load_from(Path::new(r"C:\emberwick-gibt-es-nicht\config.toml"));
        assert!(loaded.missing && loaded.problems.is_empty(), "{:?}", loaded.problems);
    }

    #[test]
    fn older_hotkey_actions_still_load() {
        let text =
            "[hotkeys]\nextra_hotkey = \"Strg+Alt+K\"\nextra_hotkey_action = \"assistant\"\n";
        let (c, problems) = Config::from_toml(text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.hotkeys.extra_hotkey_action, HotkeyAction::Assistant);
    }

    #[test]
    fn the_launcher_has_its_own_section() {
        let (c, problems) = Config::from_toml("");
        assert!(problems.is_empty());
        assert!(c.launcher.enabled && c.launcher.notes);
        assert!(crate::hotkey::Chord::parse(&c.launcher.hotkey).is_ok());
        let (c, problems) =
            Config::from_toml("[launcher]\nhotkey = \"Strg+Leertaste\"\nfiles = false\nenabled = 3\n");
        assert_eq!(c.launcher.hotkey, "Strg+Leertaste");
        assert!(!c.launcher.files);
        assert!(c.launcher.enabled, "a broken value falls back to its default");
        assert_eq!(problems.len(), 1);
        assert!(Config::default().to_toml().contains("[launcher]"));
    }

    #[test]
    fn default_extra_hotkeys_parse() {
        for text in DEFAULT_EXTRA_HOTKEYS {
            let chord = crate::hotkey::Chord::parse(text).unwrap();
            assert_eq!(chord.canonical(), *text, "canonical spelling");
        }
    }

    #[test]
    fn vision_model_falls_back_to_model() {
        let mut a = Assistant::default();
        assert_eq!(a.effective_vision_model(), DEFAULT_MODEL);
        a.vision_model = "x/y".into();
        assert_eq!(a.effective_vision_model(), "x/y");
        a.service = AiService::Anthropic;
        assert_eq!(a.chat_model(), DEFAULT_ANTHROPIC_MODEL);
        assert_eq!(a.effective_vision_model(), DEFAULT_ANTHROPIC_MODEL);
        a.service = AiService::OpenAi;
        a.openai.model = " gpt-x ".into();
        assert_eq!(
            (a.chat_model(), a.effective_vision_model()),
            ("gpt-x", "gpt-x")
        );
    }

    #[test]
    fn files_from_before_the_service_choice_stay_on_openrouter() {
        let text = "[assistant]\nmodel = \"x/y\"\nreasoning_effort = \"high\"\n\
                    [assistant.provider]\nzdr = true\n";
        let (c, problems) = Config::from_toml(text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.assistant.service, AiService::OpenRouter);
        assert_eq!(c.assistant.chat_model(), "x/y");
        assert!(c.assistant.provider.zdr);
        assert_eq!(c.assistant.anthropic, Anthropic::default());
        assert!(!c.assistant.extended_metadata);
    }

    #[test]
    fn user_prices_take_comma_or_point() {
        let mut p = Prices::default();
        assert_eq!(p.parsed(), None);
        p.input = "0,27".into();
        p.output = " 1.1 ".into();
        assert_eq!(p.parsed(), Some((0.27, 1.1, None)));
        p.cached_input = "0,07".into();
        assert_eq!(p.parsed(), Some((0.27, 1.1, Some(0.07))));
        assert_eq!(parse_price("-1"), None);
        assert_eq!(parse_price("abc"), None);
        let mut a = Assistant::default();
        assert!(a.user_prices().is_none(), "OpenRouter reports its prices");
        a.service = AiService::Anthropic;
        assert_eq!(a.user_prices(), Some(&Prices::default()));
    }

    #[test]
    fn choices_expose_toml_names_and_labels() {
        assert_eq!(KeyAction::ALL.len(), 3);
        assert_eq!(HotkeyAction::LikeCopilot.as_str(), "copilot");
        assert_eq!(KeyAction::Circle.as_str(), "circle");
        assert_eq!(Theme::Dark.label(), "Dunkel");
        assert_eq!(ReasoningEffort::XHigh.as_str(), "xhigh");
        assert_eq!(UiLanguage::En.as_str(), "en");
        let _en = crate::i18n::scoped(Lang::En);
        assert_eq!(Theme::Dark.label(), "Dark");
        assert_eq!(KeyAction::Circle.to_string(), crate::app::SCREEN_SEARCH.en);
        assert_eq!(
            UiLanguage::De.label(),
            "Deutsch",
            "language names stay in their own language"
        );
    }

    #[test]
    fn every_choice_is_registered_with_labels_in_both_languages() {
        let names = [
            "KeyAction",
            "AiService",
            "HotkeyAction",
            "ReasoningEffort",
            "ScreenContext",
            "DataCollection",
            "SpeechEngineKind",
            "OcrEngineKind",
            "Charset",
            "LensHandoff",
            "Theme",
            "UiLanguage",
            "EmbedModelKind",
            "ReadAloud",
            "WakeSensitivity",
            "IndexSpeed",
        ];
        let src = include_str!("config.rs");
        assert_eq!(
            src.matches("\nchoice!(").count(),
            names.len(),
            "a choice! enum is missing from this list and from choice_options"
        );
        for name in names {
            let options = choice_options(name).unwrap_or_else(|| panic!("{name} not registered"));
            for (toml, label) in options {
                assert!(
                    !toml.is_empty() && !label.de.is_empty() && !label.en.is_empty(),
                    "{name}"
                );
            }
        }
        assert!(choice_options("Nope").is_none());
    }

    #[test]
    fn language_is_read_from_general() {
        let (c, problems) = Config::from_toml("[general]\nlanguage = \"en\"\nautostart = true\n");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.general.language, UiLanguage::En);
        let (c, problems) = Config::from_toml("[general]\nlanguage = \"fr\"\n");
        assert_eq!(c.general.language, UiLanguage::Auto);
        assert_eq!(problems[0].key, "general.language");
    }

    #[test]
    fn the_built_in_prompt_follows_the_language() {
        let mut a = Assistant::default();
        assert_eq!(a.system_prompt, DEFAULT_SYSTEM_PROMPT.de);
        {
            let _en = crate::i18n::scoped(Lang::En);
            assert_eq!(a.effective_system_prompt(), DEFAULT_SYSTEM_PROMPT.en);
        }
        a.localize_system_prompt(Lang::En);
        assert_eq!(a.system_prompt, DEFAULT_SYSTEM_PROMPT.en);
        assert_eq!(a.effective_system_prompt(), DEFAULT_SYSTEM_PROMPT.de);
        a.system_prompt = " Sei kurz. ".into();
        a.localize_system_prompt(Lang::En);
        assert_eq!(
            a.system_prompt, " Sei kurz. ",
            "the user's own prompt stays"
        );
        assert_eq!(a.effective_system_prompt(), "Sei kurz.");
    }
}
