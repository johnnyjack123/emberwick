//! User settings, stored as TOML in [`crate::paths::config_file`].
//!
//! Field doc comments are German because the client app shows them as help texts.
//!
//! Loading never fails: a missing file gives the defaults, and a broken value only
//! resets that value (or its section), with the problem reported to the caller.
//! Unknown keys are ignored so older builds can read newer files.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Bumped when a field changes meaning; [`migrate`] upgrades older files.
pub const SCHEMA_VERSION: u32 = 1;

/// Alle Einstellungen von Circle to Search.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Version des Dateiformats. Wird von der App gepflegt.
    pub schema_version: u32,
    pub hotkeys: Hotkeys,
    pub assistant: Assistant,
    pub speech: Speech,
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
            assistant: Assistant::default(),
            speech: Speech::default(),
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Die Copilot-Taste startet den Assistenten bzw. Circle to Search.
    /// Dafür muss die App in den Windows-Einstellungen als Anbieter der Copilot-Taste
    /// ausgewählt sein (Einstellungen › Personalisierung › Texteingabe).
    pub copilot_key: bool,
    /// Was beim kurzen Tippen auf die Copilot-Taste passiert.
    pub tap_action: KeyAction,
    /// Was beim Gedrückthalten der Copilot-Taste passiert.
    pub hold_action: KeyAction,
    /// Notlösung: Die Copilot-Taste direkt abfangen (Tastatur-Hook), falls die App in
    /// den Windows-Einstellungen nicht als Anbieter auswählbar ist.
    pub hook_fallback: bool,
    /// Zusätzliches Tastenkürzel, z. B. „Strg+Alt+Leertaste“. Leer = aus.
    pub extra_hotkey: String,
    /// Was das zusätzliche Tastenkürzel startet.
    pub extra_hotkey_action: HotkeyAction,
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Assistant {
    /// KI-Dienst, der die Fragen beantwortet.
    pub service: AiService,
    /// Sprachmodell bei OpenRouter.
    pub model: String,
    /// Modell für Anfragen mit Bildschirmfoto. Leer = das obige Modell, sofern es Bilder versteht.
    pub vision_model: String,
    /// Datenschutz-Vorgaben für die Anbieter hinter OpenRouter.
    pub provider: ProviderPrivacy,
    /// Ein Dienst mit OpenAI-kompatibler Schnittstelle.
    pub openai: OpenAiCompatible,
    /// Anthropic (Claude).
    pub anthropic: Anthropic,
    /// Wie lange das Modell nachdenkt. Niedrig antwortet schneller und günstiger.
    pub reasoning_effort: ReasoningEffort,
    /// Anweisung, die jeder Unterhaltung vorangestellt wird.
    pub system_prompt: String,
    /// Wie der Bildschirm standardmäßig mitgeschickt wird. Jede Freigabe wird trotzdem bestätigt.
    pub screen_context: ScreenContext,
    /// Erweiterte Metadaten. Unter jeder Antwort auch Anbieter, Tarif und alle Token-Zahlen zeigen.
    pub extended_metadata: bool,
}

pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-6";

pub const DEFAULT_SYSTEM_PROMPT: &str = "Du bist ein hilfreicher Assistent auf einem Windows-PC. \
Antworte knapp und auf Deutsch, außer der Nutzer schreibt in einer anderen Sprache. \
Nutze Markdown, wenn es die Antwort übersichtlicher macht.";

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
            system_prompt: DEFAULT_SYSTEM_PROMPT.into(),
            screen_context: ScreenContext::Text,
            extended_metadata: false,
        }
    }
}

impl Assistant {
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenAiCompatible {
    /// Adresse der Schnittstelle.
    pub base_url: String,
    /// Sprachmodell beim Dienst.
    pub model: String,
    /// Modell für Anfragen mit Bildschirmfoto. Leer = das obige Modell.
    pub vision_model: String,
    /// Eigene Preisangaben, um Kosten zu schätzen.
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Anthropic {
    /// Sprachmodell bei Anthropic.
    pub model: String,
    /// Modell für Anfragen mit Bildschirmfoto. Leer = das obige Modell.
    pub vision_model: String,
    /// Eigene Preisangaben, um Kosten zu schätzen.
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prices {
    /// Preis für Eingabe-Tokens.
    pub input: String,
    /// Preis für Ausgabe-Tokens.
    pub output: String,
    /// Preis für Eingabe-Tokens aus dem Cache. Leer = wie Eingabe.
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderPrivacy {
    /// Nur Anbieter verwenden, die Anfragen nicht speichern oder zum Training nutzen.
    pub data_collection: DataCollection,
    /// Nur Anbieter mit „Zero Data Retention“ verwenden. Schränkt die Auswahl stark ein.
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Speech {
    /// Erkennungsmodell. Parakeet ist genauer und schneller, Whisper braucht weniger Arbeitsspeicher.
    pub engine: SpeechEngineKind,
    /// Sprache der Eingabe (ISO-Code, z. B. „de“). Leer = automatisch erkennen.
    pub language: String,
    /// Nach so viel Stille (ms) wird ein Satz abgeschlossen und erkannt.
    pub silence_ms: u32,
    /// Nach so viel Stille (ms) wird die Frage an die KI geschickt.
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

/// Texterkennung (läuft lokal).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ocr {
    /// Texterkennungs-Engine.
    pub engine: OcrEngineKind,
    /// Zeichenvorrat. „Lateinisch“ ist schneller und macht weniger Fehler bei deutschen Texten.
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

/// Circle to Search.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Circle {
    /// Wie der Ausschnitt an Google Lens übergeben wird.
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    /// Unterhaltungen speichern.
    pub enabled: bool,
    /// Bildschirmfotos und Ausschnitte im Verlauf mitspeichern (braucht Speicherplatz).
    pub store_screenshots: bool,
    /// Einträge nach so vielen Tagen löschen. 0 = nie.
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Runtime {
    /// Modul Texterkennung.
    pub ocr: RuntimeOcr,
    /// Modul Spracherkennung.
    pub stt: RuntimeStt,
}

// One table per module (`[runtime.ocr]`, `[runtime.stt]`), so modules switch
// on and off independently and later modules (embeddings, wake word) add a table
// of their own. Separate types because the defaults differ per module.
/// Modul Texterkennung.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeOcr {
    /// Andere Programme dürfen die Texterkennung nutzen.
    pub enabled: bool,
    /// Das Modell wird nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    pub idle_s: u32,
}

/// Modul Spracherkennung.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeStt {
    /// Andere Programme dürfen die Spracherkennung nutzen.
    pub enabled: bool,
    /// Das Modell wird nach so vielen Sekunden ohne Anfrage aus dem Arbeitsspeicher entfernt.
    pub idle_s: u32,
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

/// Darstellung.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    /// Farbschema.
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct General {
    /// Mit Windows starten.
    pub autostart: bool,
}

// ---------------------------------------------------------------------------
// Choices
// ---------------------------------------------------------------------------

/// Declares a settings enum with its TOML spelling and German label, so the client
/// app can build a dropdown from `ALL` without its own mapping table.
macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $toml:literal / $label:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $toml)] $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// Value as written in the TOML file.
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $toml),+ }
            }

            /// German label for the settings UI.
            pub fn label(self) -> &'static str {
                match self { $($name::$variant => $label),+ }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.label())
            }
        }
    };
}

choice!(
    /// Aktion einer Taste.
    KeyAction {
        Assistant = "assistant" / "Assistent",
        Circle = "circle" / "Circle to Search",
        None = "none" / "Nichts",
    }
);

choice!(
    /// KI-Dienst des Assistenten.
    AiService {
        OpenRouter = "openrouter" / "OpenRouter",
        OpenAi = "openai" / "OpenAI-kompatibel",
        Anthropic = "anthropic" / "Anthropic",
    }
);

choice!(
    /// Aktion des zusätzlichen Tastenkürzels. Kurz drücken und Gedrückthalten werden
    /// unterschieden, damit der Assistent auch ohne Copilot-Taste zuhört, solange man hält.
    HotkeyAction {
        LikeCopilot = "copilot" / "Wie die Copilot-Taste (tippen oder halten)",
        Assistant = "assistant" / "Assistent",
        Circle = "circle" / "Circle to Search",
        None = "none" / "Nichts",
    }
);

choice!(
    /// Denkaufwand des Modells.
    ReasoningEffort {
        None = "none" / "Aus",
        Minimal = "minimal" / "Minimal",
        Low = "low" / "Niedrig",
        Medium = "medium" / "Mittel",
        High = "high" / "Hoch",
        XHigh = "xhigh" / "Sehr hoch",
    }
);

choice!(
    /// Bildschirm-Kontext für den Assistenten.
    ScreenContext {
        Text = "text" / "Als Text (lokal erkannt)",
        Image = "image" / "Als Bild",
        Ask = "ask" / "Jedes Mal fragen",
    }
);

choice!(
    /// Speichern von Anfragen beim Anbieter.
    DataCollection {
        Deny = "deny" / "Nicht erlauben",
        Allow = "allow" / "Erlauben",
    }
);

choice!(
    /// Spracherkennungs-Modell.
    SpeechEngineKind {
        Parakeet = "parakeet" / "Parakeet (genauer)",
        Whisper = "whisper" / "Whisper (sparsamer)",
    }
);

choice!(
    /// Texterkennungs-Engine.
    OcrEngineKind {
        Paddle = "paddle" / "PaddleOCR",
        Windows = "windows" / "Windows-Texterkennung",
    }
);

choice!(
    /// Zeichenvorrat der Texterkennung.
    Charset {
        Latin = "latin" / "Lateinisch",
        Full = "full" / "Alle Zeichen",
    }
);

choice!(
    /// Übergabe an Google Lens.
    LensHandoff {
        File = "file" / "Lokale Datei im Browser",
        Server = "server" / "Lokaler Server",
    }
);

choice!(
    /// Farbschema.
    Theme {
        System = "system" / "Wie Windows",
        Light = "light" / "Hell",
        Dark = "dark" / "Dunkel",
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
        let (config, missing, problems) = match std::fs::read_to_string(path) {
            Ok(text) => {
                let (config, problems) = Self::from_toml(&text);
                (config, false, problems)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (Config::default(), true, Vec::new())
            }
            Err(e) => (
                Config::default(),
                false,
                vec![ConfigProblem {
                    key: String::new(),
                    message: format!("Datei nicht lesbar: {e}"),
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
                    message: format!("Ungültiges TOML, Standardwerte werden verwendet: {e}"),
                });
                return (Config::default(), problems);
            }
        };

        let version = match table.get("schema_version") {
            None => SCHEMA_VERSION,
            Some(v) => match v.as_integer().and_then(|n| u32::try_from(n).ok()) {
                Some(n) => n,
                None => {
                    problems.push(problem("schema_version", "keine gültige Zahl"));
                    SCHEMA_VERSION
                }
            },
        };
        migrate(&mut table, version);

        let config = Config {
            schema_version: SCHEMA_VERSION,
            hotkeys: section(&table, "hotkeys", &mut problems),
            assistant: section(&table, "assistant", &mut problems),
            speech: section(&table, "speech", &mut problems),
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
        format!(
            "# Einstellungen von {}. Am einfachsten über die App ändern;\n\
             # unbekannte oder ungültige Werte werden ignoriert.\n\n{body}",
            crate::app::DISPLAY_NAME
        )
    }

    /// Saves to the user's config file.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&crate::paths::config_file())
    }

    /// Writes a temp file next to `path` and renames it over the target, so a crash
    /// or a concurrent reader never sees a half-written file.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(self.to_toml().as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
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
        problems.push(problem(name, "muss ein Abschnitt sein"));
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

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cts-config-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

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
        assert!(c.runtime.ocr.enabled && c.runtime.stt.enabled);
        assert_eq!((c.runtime.ocr.idle_s, c.runtime.stt.idle_s), (60, 120));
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
        c.ui.theme = Theme::Dark;
        let (back, problems) = Config::from_toml(&c.to_toml());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(back, c);
    }

    #[test]
    fn saved_file_is_human_readable() {
        let text = Config::default().to_toml();
        assert!(text.starts_with("# Einstellungen von Circle to Search"));
        for header in [
            "[hotkeys]",
            "[assistant]",
            "[assistant.provider]",
            "[assistant.openai]",
            "[assistant.anthropic.prices]",
            "[speech]",
            "[runtime.ocr]",
            "[runtime.stt]",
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
        let dir = temp_dir("missing");
        let loaded = Config::load_from(&dir.join("nope.toml"));
        assert!(loaded.missing);
        assert!(loaded.problems.is_empty());
        assert_eq!(loaded.config, Config::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_is_atomic_and_loadable() {
        let dir = temp_dir("save");
        let path = dir.join("sub").join("config.toml");
        let mut c = Config::default();
        c.history.retention_days = 7;
        c.save_to(&path).unwrap();
        c.history.retention_days = 8;
        c.save_to(&path).unwrap();
        assert!(!path.with_extension("toml.tmp").exists());
        let loaded = Config::load_from(&path);
        assert!(!loaded.missing && loaded.problems.is_empty());
        assert_eq!(loaded.config.history.retention_days, 8);
        let _ = std::fs::remove_dir_all(dir);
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
    fn default_extra_hotkeys_parse() {
        for text in DEFAULT_EXTRA_HOTKEYS {
            let chord = crate::hotkey::Chord::parse(text).unwrap();
            assert_eq!(chord.to_string(), *text, "canonical spelling");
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
    }
}
