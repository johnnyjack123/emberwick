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
pub const SCHEMA_VERSION: u32 = 4;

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

/// Copilot-Taste.
/// en: Copilot key.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Notlösung: Die Copilot-Taste direkt abfangen (Tastatur-Hook), falls die App in
    /// den Windows-Einstellungen nicht als Anbieter auswählbar ist.
    /// en: Workaround: catch the Copilot key directly (keyboard hook) if the app
    /// cannot be chosen as its provider in Windows.
    pub hook_fallback: bool,
}

/// Ein Tastenkürzel, das eine App öffnet.
/// en: A shortcut that opens an app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcut {
    /// Die Taste oder Kombination: `copilot` für die Copilot-Taste, sonst z. B. „Alt+Leertaste“.
    /// en: The key or combination: `copilot` for the Copilot key, else e.g. "Alt+Space".
    pub keys: String,
    /// Kurz drücken oder gedrückt halten.
    /// en: Tap or hold.
    pub press: Press,
}

/// How the Copilot key is written in [`Shortcut::keys`].
pub const COPILOT_KEYS: &str = "copilot";

impl Shortcut {
    pub fn new(keys: &str, press: Press) -> Shortcut {
        Shortcut {
            keys: keys.into(),
            press,
        }
    }

    pub fn copilot(press: Press) -> Shortcut {
        Shortcut::new(COPILOT_KEYS, press)
    }

    pub fn is_copilot(&self) -> bool {
        self.keys.trim().eq_ignore_ascii_case(COPILOT_KEYS)
    }
}

impl Default for Shortcut {
    fn default() -> Self {
        Shortcut::new("", Press::Tap)
    }
}

/// The apps that can be switched on and off, each with its own shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum App {
    Assistant,
    Circle,
    Launcher,
}

impl App {
    pub const ALL: [App; 3] = [App::Assistant, App::Circle, App::Launcher];

    /// Its section in the config file.
    pub fn section(self) -> &'static str {
        match self {
            App::Assistant => "assistant",
            App::Circle => "circle",
            App::Launcher => "launcher",
        }
    }

    pub fn name(self) -> Text {
        match self {
            App::Assistant => crate::app::ASSISTANT,
            App::Circle => crate::app::SCREEN_SEARCH,
            App::Launcher => crate::app::LAUNCHER,
        }
    }
}

/// Launcher: ein Suchfenster für Apps, Dateien und Notizen.
/// en: Launcher: a search window for apps, files and notes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Launcher {
    /// Schnellsuche einschalten. Aus öffnet sie nichts mehr.
    /// en: Switch the quick search on. When off, nothing opens it.
    pub enabled: bool,
    /// Tastenkürzel der Schnellsuche. Ein zweiter Druck schließt sie wieder.
    /// en: Shortcuts of the quick search. Pressing one again closes it.
    pub shortcuts: Vec<Shortcut>,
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
            shortcuts: vec![Shortcut::new(DEFAULT_LAUNCHER_HOTKEY, Press::Tap)],
            apps: true,
            files: true,
            notes: true,
            photos: true,
            ask_assistant: true,
            web_search: true,
        }
    }
}

/// Suggested shortcuts for keyboards without a Copilot key, best first. The installer
/// gives the first one no other program has registered to the assistant (hold) and the
/// screen search (tap).
pub const DEFAULT_EXTRA_HOTKEYS: &[&str] = &[
    // The example the settings page has always shown; Windows itself does not use it.
    "Strg+Alt+Leertaste",
    "Strg+Alt+Umschalt+Leertaste",
    "Strg+Alt+C",
];

/// Assistent (Pille).
/// en: Assistant (pill).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Assistant {
    /// Assistent einschalten. Aus öffnet ihn nichts mehr, und das Weckwort hört nicht zu.
    /// en: Switch the assistant on. When off, nothing opens it and the wake word doesn't listen.
    pub enabled: bool,
    /// Tastenkürzel des Assistenten.
    /// en: Shortcuts of the assistant.
    pub shortcuts: Vec<Shortcut>,
    /// Kennung des KI-Anbieters, der gerade antwortet. Wird in der Liste gewählt.
    /// en: ID of the AI provider that answers. Chosen in the list.
    pub active: String,
    /// KI-Anbieter, zwischen denen du wechseln kannst.
    /// en: AI providers you can switch between.
    pub providers: Vec<Provider>,
    /// Datenschutz-Vorgaben für die Anbieter hinter OpenRouter.
    /// en: Privacy requirements for the providers behind OpenRouter.
    pub provider: ProviderPrivacy,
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
    /// Stimme für deutsche Sätze. Leer = automatisch: die erste eigene Stimme, sonst die Standardstimme von Windows.
    /// en: Voice for German sentences. Empty = automatic: the first own voice, otherwise the Windows default voice.
    pub voice_de: String,
    /// Stimme für englische Sätze. Leer = automatisch: die erste eigene Stimme, sonst die Standardstimme von Windows.
    /// en: Voice for English sentences. Empty = automatic: the first own voice, otherwise the Windows default voice.
    pub voice_en: String,
    /// Sprechtempo beim Vorlesen in Prozent. 100 = normal.
    /// en: Speaking rate when reading aloud, in percent. 100 = normal.
    pub speech_rate: u32,
    /// Erweiterte Metadaten. Unter jeder Antwort auch Anbieter, Tarif und alle Token-Zahlen zeigen.
    /// en: Extended metadata. Also show provider, pricing and all token counts under every answer.
    pub extended_metadata: bool,
    /// Ohne Internet. Welcher Anbieter antwortet, solange der Computer offline ist: einer, der auf diesem Gerät läuft (Foundry Local, LM Studio, Ollama). Leer = nicht wechseln.
    /// en: Without internet. Which provider answers while the computer is offline: one that runs on this device (Foundry Local, LM Studio, Ollama). Empty = don't switch.
    pub offline_provider: String,
    /// Recherche im Web.
    /// en: Web research.
    pub web: Web,
}

pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-6";
/// The model "Set up Foundry Local" downloads; Foundry picks the GPU or CPU
/// variant itself.
pub const FOUNDRY_MODEL: &str = "phi-4-mini";
/// The fixed port "Set up Foundry Local" gives Foundry Local; its own default
/// (`auto`) changes on every start.
pub const FOUNDRY_PORT: u16 = 5273;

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
        let openrouter = Provider::new(AiService::OpenRouter, AiService::OpenRouter.as_str());
        Self {
            enabled: true,
            // Holding the key is push-to-talk: the pill sends when the key is released.
            shortcuts: vec![Shortcut::copilot(Press::Hold)],
            active: openrouter.id.clone(),
            providers: vec![openrouter],
            provider: ProviderPrivacy::default(),
            reasoning_effort: ReasoningEffort::Low,
            system_prompt: DEFAULT_SYSTEM_PROMPT.get().into(),
            screen_context: ScreenContext::Text,
            read_aloud: ReadAloud::Voice,
            voice_de: String::new(),
            voice_en: String::new(),
            speech_rate: 100,
            extended_metadata: false,
            web: Web::default(),
            offline_provider: String::new(),
        }
    }
}

impl Assistant {
    pub const MIN_SPEECH_RATE: u32 = 50;
    pub const MAX_SPEECH_RATE: u32 = 200;

    /// A rate in percent as a factor of the voice's normal speed, within the limits.
    pub fn rate_factor(percent: u32) -> f32 {
        percent.clamp(Self::MIN_SPEECH_RATE, Self::MAX_SPEECH_RATE) as f32 / 100.0
    }

    /// [`Assistant::speech_rate`] as a factor of the voice's normal speed.
    pub fn speech_rate_factor(&self) -> f32 {
        Self::rate_factor(self.speech_rate)
    }

    /// The voice chosen for reading `lang` aloud; `None` = the automatic one.
    pub fn voice(&self, lang: Lang) -> Option<&str> {
        let v = match lang {
            Lang::De => self.voice_de.trim(),
            Lang::En => self.voice_en.trim(),
        };
        (!v.is_empty()).then_some(v)
    }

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

    /// The provider that answers: the chosen one, else the first; `None` only for an
    /// empty list.
    pub fn active_provider(&self) -> Option<&Provider> {
        self.providers
            .iter()
            .find(|p| p.id == self.active)
            .or_else(|| self.providers.first())
    }
}

/// Ein KI-Anbieter: wohin die Fragen gehen und welches Modell antwortet.
/// en: An AI provider: where questions go and which model answers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Provider {
    /// Interne Kennung, unter der auch der API-Schlüssel liegt. Wird von der App vergeben.
    /// en: Internal ID, also the name the API key is stored under. Assigned by the app.
    pub id: String,
    /// Name in der Liste.
    /// en: Name in the list.
    pub name: String,
    /// Art des Dienstes.
    /// en: Kind of service.
    pub kind: AiService,
    /// Adresse der Schnittstelle.
    /// en: API address.
    pub base_url: String,
    /// Sprachmodell.
    /// en: Language model.
    pub model: String,
    /// Modell für Anfragen mit Bildschirmfoto. Leer = das obige Modell.
    /// en: Model for requests with a screenshot. Empty = the model above.
    pub vision_model: String,
    /// Lokaler Server, den die App bei Bedarf startet.
    /// en: Local server the app starts when needed.
    pub local_server: LocalServer,
    /// Eigene Preisangaben, um Kosten zu schätzen.
    /// en: Your own prices, to estimate costs.
    pub prices: Prices,
}

impl Default for Provider {
    fn default() -> Self {
        Provider::new(AiService::OpenRouter, AiService::OpenRouter.as_str())
    }
}

impl Provider {
    /// A provider of `kind` with its defaults, named after the kind.
    pub fn new(kind: AiService, id: &str) -> Provider {
        Provider {
            id: id.to_string(),
            name: kind.label().to_string(),
            kind,
            base_url: kind.default_base_url().to_string(),
            model: kind.default_model().to_string(),
            vision_model: String::new(),
            local_server: LocalServer::None,
            prices: Prices::default(),
        }
    }

    /// An OpenAI-compatible entry filled in from `preset`, with a fresh id.
    pub fn from_preset(preset: Preset, id: &str) -> Provider {
        let mut p = Provider::new(AiService::OpenAi, id);
        p.name = preset.name().to_string();
        p.base_url = preset.base_url();
        p.model = preset.model().to_string();
        p.local_server = preset.local_server();
        p
    }

    /// The language model as entered.
    pub fn chat_model(&self) -> &str {
        self.model.trim()
    }

    /// The image model as entered; empty = the chat model.
    pub fn vision_model(&self) -> &str {
        self.vision_model.trim()
    }

    /// Model for requests that carry an image.
    pub fn effective_vision_model(&self) -> &str {
        match self.vision_model() {
            "" => self.chat_model(),
            vision => vision,
        }
    }

    /// Prices the user entered; OpenRouter reports its own, and a model on a
    /// local server costs nothing per token.
    pub fn user_prices(&self) -> Option<&Prices> {
        match self.kind {
            AiService::OpenRouter => None,
            AiService::OpenAi if self.local_server != LocalServer::None => None,
            AiService::OpenAi | AiService::Anthropic => Some(&self.prices),
        }
    }

    /// The local server to start on demand; only for compatible services.
    pub fn local_server(&self) -> LocalServer {
        match self.kind {
            AiService::OpenAi => self.local_server,
            AiService::OpenRouter | AiService::Anthropic => LocalServer::None,
        }
    }

    /// Name for messages: the one in the list, else the kind's.
    pub fn display_name(&self) -> &str {
        match self.name.trim() {
            "" => self.kind.label(),
            name => name,
        }
    }
}

impl AiService {
    /// OpenRouter and Anthropic only answer with a key; compatible servers may not
    /// need one (local servers never do).
    pub fn needs_key(self) -> bool {
        matches!(self, AiService::OpenRouter | AiService::Anthropic)
    }

    /// Whether the address is the user's to choose.
    pub fn has_base_url(self) -> bool {
        self == AiService::OpenAi
    }

    /// Address of a new provider.
    pub fn default_base_url(self) -> &'static str {
        match self {
            AiService::OpenAi => "https://api.openai.com/v1",
            AiService::OpenRouter | AiService::Anthropic => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            AiService::OpenRouter => DEFAULT_MODEL,
            AiService::Anthropic => DEFAULT_ANTHROPIC_MODEL,
            AiService::OpenAi => "",
        }
    }
}

/// Well-known servers with an OpenAI-compatible API, to fill in a new entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    FoundryLocal,
    LmStudio,
    Ollama,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::FoundryLocal, Preset::LmStudio, Preset::Ollama];

    pub fn name(self) -> &'static str {
        match self {
            Preset::FoundryLocal => "Foundry Local",
            Preset::LmStudio => "LM Studio",
            Preset::Ollama => "Ollama",
        }
    }

    pub fn base_url(self) -> String {
        match self {
            Preset::FoundryLocal => format!("http://127.0.0.1:{FOUNDRY_PORT}/v1"),
            Preset::LmStudio => "http://localhost:1234/v1".into(),
            Preset::Ollama => "http://localhost:11434/v1".into(),
        }
    }

    /// The model to start with; LM Studio and Ollama serve what the user loaded.
    pub fn model(self) -> &'static str {
        match self {
            Preset::FoundryLocal => FOUNDRY_MODEL,
            Preset::LmStudio | Preset::Ollama => "",
        }
    }

    pub fn local_server(self) -> LocalServer {
        match self {
            Preset::FoundryLocal => LocalServer::Foundry,
            Preset::LmStudio | Preset::Ollama => LocalServer::None,
        }
    }
}

/// A fresh provider id for `kind` among `taken`. The kind's own name comes first:
/// keys stored for the single service of older versions live under those ids, so a
/// re-added provider finds its key again.
pub fn new_provider_id<'a>(kind: AiService, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    let base = kind.as_str();
    let free = |id: &str| !taken.clone().any(|t| t == id);
    if free(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| free(id))
        .unwrap_or_else(|| base.to_string())
}

/// Recherche im Web. Suchergebnisse und Seiten gelten nur als Daten, nie als Anweisung.
/// en: Web research. Search results and pages count as data only, never as instructions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Web {
    /// Im Web recherchieren. Der Assistent darf dann suchen und Seiten lesen; jede Suche zeigt er an.
    /// en: Research on the web. The assistant may then search and read pages; it shows every search.
    pub enabled: bool,
    /// Suchmaschine. Ohne Schlüssel oder Adresse sucht der Assistent in der Wikipedia.
    /// en: Search engine. Without a key or address, the assistant searches Wikipedia.
    pub engine: SearchEngine,
    /// Adresse deiner SearXNG-Instanz, z. B. https://suche.example.org.
    /// en: Address of your SearXNG instance, for example https://search.example.org.
    pub searxng_url: String,
    /// Anmeldung bei SearXNG.
    /// en: SearXNG sign-in.
    pub searxng_auth: SearxngAuth,
    /// Benutzername für SearXNG.
    /// en: User name for SearXNG.
    pub searxng_user: String,
    /// Name des Headers mit dem Schlüssel, z. B. „X-API-Key“.
    /// en: Name of the header carrying the key, for example "X-API-Key".
    pub searxng_header: String,
}

impl Default for Web {
    fn default() -> Self {
        Self {
            enabled: false,
            engine: SearchEngine::Wikipedia,
            searxng_url: String::new(),
            searxng_auth: SearxngAuth::None,
            searxng_user: String::new(),
            searxng_header: "X-API-Key".into(),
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
/// darauf wie jedes andere Programm, mit deiner Zustimmung in der Laufzeit.
/// en: Wake word: the assistant opens when you say one of your wake words. It listens for
/// it like any other program, with your consent in the runtime.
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
    /// Bildschirmsuche einschalten. Aus öffnet sie nichts mehr.
    /// en: Switch the screen search on. When off, nothing opens it.
    pub enabled: bool,
    /// Tastenkürzel der Bildschirmsuche.
    /// en: Shortcuts of the screen search.
    pub shortcuts: Vec<Shortcut>,
    /// Wie der Ausschnitt an Google Lens übergeben wird.
    /// en: How the selection is handed to Google Lens.
    pub lens_handoff: LensHandoff,
}

impl Default for Circle {
    fn default() -> Self {
        Self {
            enabled: true,
            shortcuts: vec![Shortcut::copilot(Press::Tap)],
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
    /// Modul Notizsuche.
    /// en: Note search module.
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
    /// Lokales Sprachmodell (Foundry Local).
    /// en: Local language model (Foundry Local).
    pub llm: RuntimeLlm,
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
            llm: RuntimeLlm::default(),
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

/// Modul Sprachmodell (Foundry Local).
/// en: Language model module (Foundry Local).
// Foundry Local serves the model; the runtime starts it and loads the model for every
// program (`llm.endpoint`), and Foundry stops itself after the idle time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeLlm {
    /// Programme dürfen das lokale Sprachmodell über die Laufzeit starten lassen.
    /// en: Programs may have the runtime start the local language model.
    pub enabled: bool,
    /// Foundry Local beendet sich nach so vielen Sekunden ohne Anfrage und gibt den Arbeitsspeicher frei (auf ganze Minuten aufgerundet).
    /// en: Foundry Local stops after this many seconds without a request and frees the memory (rounded up to whole minutes).
    pub idle_s: u32,
}

impl Default for RuntimeLlm {
    fn default() -> Self {
        // Loading takes ~8 s and holds ~4 GB: a conversation's follow-ups come within minutes.
        Self {
            enabled: true,
            idle_s: 600,
        }
    }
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
    /// Andere Programme dürfen Texte in Vektoren umwandeln lassen, mit denen sie nach Bedeutung suchen.
    /// en: Other programs may have texts turned into vectors, which they search by meaning with.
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

/// Modul Notizsuche.
/// en: Note search module.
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
        "Press" => Press::OPTIONS,
        "AiService" => AiService::OPTIONS,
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
        "SearchEngine" => SearchEngine::OPTIONS,
        "LocalServer" => LocalServer::OPTIONS,
        "SearxngAuth" => SearxngAuth::OPTIONS,
        _ => return None,
    })
}

choice!(
    /// How a shortcut is pressed. When two apps share a key, it decides which one opens;
    /// an app alone on a key gets both (the assistant listens while it is held).
    Press {
        Tap = "tap" / Text::new("Kurz drücken", "Tap"),
        Hold = "hold" / Text::new("Gedrückt halten", "Press and hold"),
    }
);

choice!(
    /// Kind of AI service a provider is.
    AiService {
        OpenRouter = "openrouter" / Text::new("OpenRouter", "OpenRouter"),
        OpenAi = "openai" / Text::new("OpenAI-kompatibel", "OpenAI-compatible"),
        Anthropic = "anthropic" / Text::new("Anthropic", "Anthropic"),
    }
);

choice!(
    /// A local server the app starts when its address does not answer.
    LocalServer {
        None = "none" / Text::new("Keiner (läuft selbst)", "None (runs by itself)"),
        Foundry = "foundry" / Text::new("Foundry Local", "Foundry Local"),
    }
);

choice!(
    /// Where the assistant searches the web.
    SearchEngine {
        Wikipedia = "wikipedia" / Text::new("Nur Wikipedia (ohne Schlüssel)", "Wikipedia only (no key)"),
        Searxng = "searxng" / Text::new("SearXNG (eigene Instanz)", "SearXNG (your own instance)"),
        Brave = "brave" / Text::new("Brave Search", "Brave Search"),
        Tavily = "tavily" / Text::new("Tavily", "Tavily"),
    }
);

choice!(
    /// How the assistant signs in to a SearXNG instance.
    SearxngAuth {
        None = "none" / Text::new("Keine", "None"),
        Basic = "basic" / Text::new("Benutzername und Passwort", "User name and password"),
        Header = "header" / Text::new("Schlüssel in einem Header", "Key in a header"),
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
    pub fn enabled(&self, app: App) -> bool {
        match app {
            App::Assistant => self.assistant.enabled,
            App::Circle => self.circle.enabled,
            App::Launcher => self.launcher.enabled,
        }
    }

    pub fn shortcuts(&self, app: App) -> &[Shortcut] {
        match app {
            App::Assistant => &self.assistant.shortcuts,
            App::Circle => &self.circle.shortcuts,
            App::Launcher => &self.launcher.shortcuts,
        }
    }

    pub fn shortcuts_mut(&mut self, app: App) -> &mut Vec<Shortcut> {
        match app {
            App::Assistant => &mut self.assistant.shortcuts,
            App::Circle => &mut self.circle.shortcuts,
            App::Launcher => &mut self.launcher.shortcuts,
        }
    }

    /// An app that is switched on opens with the Copilot key, so the background process
    /// needs it (and the hook, if wanted).
    pub fn uses_copilot_key(&self) -> bool {
        App::ALL
            .into_iter()
            .any(|a| self.enabled(a) && self.shortcuts(a).iter().any(Shortcut::is_copilot))
    }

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

/// Upgrades a file written by an older schema in place. The checks look at the
/// content, not only at the version: a hand-written file may lack the version.
fn migrate(table: &mut toml::Table, _from: u32) {
    if let Some(toml::Value::Table(assistant)) = table.get_mut("assistant") {
        migrate_to_provider_list(assistant);
    }
    migrate_voices_to_assistant(table);
    migrate_to_app_shortcuts(table);
}

/// Schema 3 kept the shortcuts in `[hotkeys]`: the Copilot key with an action for tap and
/// one for hold, an extra shortcut with its own action, and `[launcher] hotkey`. They
/// become the `shortcuts` of the apps they opened, without losing one: an app the Copilot
/// key opened on tap and on hold gets it once, for holding (alone on a key it gets both
/// anyway); the extra shortcut "like the Copilot key" follows the Copilot key's actions.
/// A list already in the new place wins. Missing old values count with their old defaults.
fn migrate_to_app_shortcuts(table: &mut toml::Table) {
    const OLD: [&str; 5] = [
        "copilot_key",
        "tap_action",
        "hold_action",
        "extra_hotkey",
        "extra_hotkey_action",
    ];
    let old_launcher = table
        .get("launcher")
        .and_then(toml::Value::as_table)
        .is_some_and(|l| l.contains_key("hotkey"));
    let hotkeys = match table.get_mut("hotkeys") {
        Some(toml::Value::Table(h)) => Some(h),
        _ => None,
    };
    let mut old = toml::Table::new();
    if let Some(h) = hotkeys {
        for key in OLD {
            if let Some(v) = h.remove(key) {
                old.insert(key.into(), v);
            }
        }
    }
    if old.is_empty() && !old_launcher {
        return;
    }
    let text = |key: &str, default: &str| -> String {
        old.get(key)
            .and_then(toml::Value::as_str)
            .unwrap_or(default)
            .trim()
            .to_string()
    };
    let copilot = old.get("copilot_key").and_then(toml::Value::as_bool).unwrap_or(true);
    let (tap, hold) = (text("tap_action", "circle"), text("hold_action", "assistant"));
    let (extra, extra_action) = (text("extra_hotkey", ""), text("extra_hotkey_action", "copilot"));
    // How the Copilot key opened `app`: holding first, since alone on a key it gets both.
    let like_copilot = |app: &str| {
        if hold == app {
            Some(Press::Hold)
        } else if tap == app {
            Some(Press::Tap)
        } else {
            None
        }
    };
    let mut lists: Vec<(&str, Vec<Shortcut>)> = Vec::new();
    if !old.is_empty() {
        for app in ["assistant", "circle"] {
            let mut list = Vec::new();
            if copilot && let Some(press) = like_copilot(app) {
                list.push(Shortcut::copilot(press));
            }
            if !extra.is_empty() {
                let press = match (extra_action.as_str(), app) {
                    ("copilot", _) => like_copilot(app),
                    ("assistant", "assistant") => Some(Press::Hold),
                    ("circle", "circle") => Some(Press::Tap),
                    _ => None,
                };
                if let Some(press) = press {
                    list.push(Shortcut::new(&extra, press));
                }
            }
            lists.push((app, list));
        }
    }
    let launcher_keys = table
        .get_mut("launcher")
        .and_then(toml::Value::as_table_mut)
        .and_then(|l| l.remove("hotkey"));
    if old_launcher {
        let keys = launcher_keys
            .as_ref()
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let list = if keys.is_empty() {
            Vec::new()
        } else {
            vec![Shortcut::new(&keys, Press::Tap)]
        };
        lists.push(("launcher", list));
    }
    for (section, list) in lists {
        let entry = table
            .entry(section)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let toml::Value::Table(t) = entry else {
            continue;
        };
        if t.contains_key("shortcuts") {
            continue;
        }
        if let Ok(value) = toml::Value::try_from(&list) {
            t.insert("shortcuts".into(), value);
        }
    }
}

/// Schema 2 kept the voices and the rate in `[tts]`, and the runtime read them aloud with
/// them for every program. Only the assistant offered them, so they become its own
/// (`[assistant] voice_de`, `voice_en`, `speech_rate`), which it sends with each request;
/// the runtime chooses automatically for everyone else. Values already in `[assistant]`
/// win. `[tts]` is dropped: nothing reads it, and the next save leaves it out.
fn migrate_voices_to_assistant(table: &mut toml::Table) {
    let Some(toml::Value::Table(tts)) = table.remove("tts") else {
        return;
    };
    let assistant = table
        .entry("assistant")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let toml::Value::Table(a) = assistant else {
        // Broken; `section` reports it and uses the defaults.
        return;
    };
    for (old, new) in [("voice_de", "voice_de"), ("voice_en", "voice_en"), ("rate", "speech_rate")] {
        if let Some(v) = tts.get(old)
            && !a.contains_key(new)
        {
            a.insert(new.into(), v.clone());
        }
    }
}

/// Schema 1 had one service choice (`service`), OpenRouter's fields at the top of
/// `[assistant]` and a table each for the compatible service and Anthropic. They
/// become entries of `providers`; a service the user never set up is left out. The
/// ids are the old service names, which keeps the stored API keys working (see
/// `emberwick_store::secrets::provider_key_name`).
fn migrate_to_provider_list(a: &mut toml::Table) {
    const OLD: [&str; 5] = ["service", "model", "vision_model", "openai", "anthropic"];
    if a.contains_key("providers") || !OLD.iter().any(|k| a.contains_key(*k)) {
        return;
    }
    let service = match a.remove("service") {
        Some(toml::Value::String(s)) => s,
        _ => AiService::OpenRouter.as_str().to_string(),
    };
    let text = |t: &toml::Table, key: &str| -> String {
        t.get(key)
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let mut providers = toml::value::Array::new();

    let mut openrouter = toml::Table::new();
    openrouter.insert("id".into(), "openrouter".into());
    openrouter.insert("name".into(), "OpenRouter".into());
    openrouter.insert("kind".into(), "openrouter".into());
    let model = match text(a, "model") {
        m if m.is_empty() => DEFAULT_MODEL.to_string(),
        m => m,
    };
    openrouter.insert("model".into(), model.into());
    openrouter.insert("vision_model".into(), text(a, "vision_model").into());
    a.remove("model");
    a.remove("vision_model");
    providers.push(openrouter.into());

    if let Some(toml::Value::Table(openai)) = a.remove("openai") {
        let model = text(&openai, "model");
        if service == "openai" || !model.is_empty() {
            let base_url = text(&openai, "base_url");
            let mut p = openai.clone();
            p.insert("id".into(), "openai".into());
            p.insert("name".into(), host_name(&base_url).into());
            p.insert("kind".into(), "openai".into());
            providers.push(p.into());
        }
    } else if service == "openai" {
        let mut p = toml::Table::new();
        p.insert("id".into(), "openai".into());
        p.insert("name".into(), "OpenAI".into());
        p.insert("kind".into(), "openai".into());
        providers.push(p.into());
    }

    let anthropic = match a.remove("anthropic") {
        Some(toml::Value::Table(t)) => Some(t),
        _ => None,
    };
    let used = anthropic.as_ref().is_some_and(|t| {
        let model = text(t, "model");
        let prices = t
            .get("prices")
            .and_then(toml::Value::as_table)
            .is_some_and(|p| p.values().any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty())));
        (!model.is_empty() && model != DEFAULT_ANTHROPIC_MODEL)
            || !text(t, "vision_model").is_empty()
            || prices
    });
    if service == "anthropic" || used {
        let mut p = anthropic.unwrap_or_default();
        p.insert("id".into(), "anthropic".into());
        p.insert("name".into(), "Anthropic".into());
        p.insert("kind".into(), "anthropic".into());
        providers.push(p.into());
    }

    let active = match service.as_str() {
        "openai" | "anthropic" => service.clone(),
        _ => "openrouter".to_string(),
    };
    a.insert("active".into(), active.into());
    a.insert("providers".into(), providers.into());
}

/// `http://localhost:1234/v1` -> `localhost:1234`; a name for a migrated service.
fn host_name(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    match rest.split(['/', '?', '#']).next().unwrap_or("") {
        "" => "OpenAI".to_string(),
        "api.openai.com" => "OpenAI".to_string(),
        "localhost:1234" | "127.0.0.1:1234" => "LM Studio".to_string(),
        "localhost:11434" | "127.0.0.1:11434" => "Ollama".to_string(),
        host => host.to_string(),
    }
}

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
        assert!(c.assistant.enabled && c.circle.enabled && c.launcher.enabled);
        assert_eq!(c.assistant.shortcuts, [Shortcut::copilot(Press::Hold)]);
        assert_eq!(c.circle.shortcuts, [Shortcut::copilot(Press::Tap)]);
        assert_eq!(c.launcher.shortcuts, [Shortcut::new("Alt+Leertaste", Press::Tap)]);
        assert!(c.uses_copilot_key());
        assert!(!c.hotkeys.hook_fallback);
        let p = c.assistant.active_provider().unwrap();
        assert_eq!((p.id.as_str(), p.kind), ("openrouter", AiService::OpenRouter));
        assert_eq!(p.model, "deepseek/deepseek-v4.1-flash");
        assert_eq!(c.assistant.providers.len(), 1);
        assert!(!c.assistant.web.enabled, "online research is off until the user turns it on");
        assert_eq!(c.assistant.web.engine, SearchEngine::Wikipedia);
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
        assert_eq!((c.assistant.speech_rate, c.assistant.voice(Lang::De)), (100, None));
        assert!(c.runtime.tts.enabled);
        assert_eq!(c.runtime.tts.idle_s, 30);
        assert!(c.runtime.photos.enabled && c.launcher.photos);
        assert_eq!(c.runtime.photos.idle_s, 180);
        assert_eq!(c.runtime.llm.idle_s, 600);
        assert!(c.runtime.llm.enabled);
    }

    #[test]
    fn read_aloud_settings_are_read() {
        let (c, problems) = Config::from_toml(
            "[assistant]\nread_aloud = \"always\"\nvoice_en = \" onecore:en-US:Zira \"\nspeech_rate = 500\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        let a = &c.assistant;
        assert_eq!(a.read_aloud, ReadAloud::Always);
        assert_eq!(a.voice(Lang::En), Some("onecore:en-US:Zira"));
        assert_eq!(a.voice(Lang::De), None);
        assert_eq!(a.speech_rate_factor(), 2.0, "clamped");
        assert_eq!(Assistant::rate_factor(10), 0.5, "clamped");
    }

    /// A file of schema 2 with the voices where the runtime read them for every program.
    const SCHEMA_2: &str = "schema_version = 2\n\
        [assistant]\nactive = \"openrouter\"\nread_aloud = \"always\"\n\
        [[assistant.providers]]\nid = \"openrouter\"\nname = \"OpenRouter\"\nkind = \"openrouter\"\n\
        [tts]\nvoice_de = \"pocket:de-DE:vera\"\nvoice_en = \"onecore:en-US:Zira\"\nrate = 120\n";

    #[test]
    fn the_voices_become_the_assistants() {
        let (c, problems) = Config::from_toml(SCHEMA_2);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.schema_version, SCHEMA_VERSION);
        let a = &c.assistant;
        assert_eq!(a.voice(Lang::De), Some("pocket:de-DE:vera"));
        assert_eq!(a.voice(Lang::En), Some("onecore:en-US:Zira"));
        assert_eq!((a.speech_rate, a.read_aloud), (120, ReadAloud::Always));
        assert_eq!(a.providers.len(), 1, "the rest of the section stays");
        // Saved again, `[tts]` is gone and the new shape loads as it is.
        let text = c.to_toml();
        assert!(!text.contains("[tts]"), "{text}");
        let (again, problems) = Config::from_toml(&text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(again, c);

        // Values already in `[assistant]` win; a file without the section gets one.
        let both = SCHEMA_2.replace("read_aloud", "speech_rate = 90\nread_aloud");
        let (c, _) = Config::from_toml(&both);
        assert_eq!(c.assistant.speech_rate, 90);
        assert_eq!(c.assistant.voice(Lang::De), Some("pocket:de-DE:vera"));
        let (c, problems) = Config::from_toml("[tts]\nrate = 80\n");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!((c.assistant.speech_rate, c.assistant.voice(Lang::En)), (80, None));
        // A broken value is reported under its new name and resets only itself.
        let (c, problems) = Config::from_toml("[tts]\nrate = \"schnell\"\nvoice_de = \"onecore:de-DE:Katja\"\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].key, "assistant.speech_rate");
        assert_eq!(c.assistant.voice(Lang::De), Some("onecore:de-DE:Katja"));
        assert_eq!(c.assistant.speech_rate, 100);
    }

    #[test]
    fn round_trips_through_toml() {
        let mut c = Config::default();
        c.assistant.shortcuts.push(Shortcut::new("Strg+Alt+Leertaste", Press::Hold));
        c.assistant.providers[0].vision_model = "some/vision".into();
        let mut local = Provider::new(AiService::OpenAi, "openai");
        local.base_url = "http://localhost:1234/v1".into();
        local.prices.input = "0,5".into();
        c.assistant.providers.push(local);
        c.assistant.providers.push(Provider::from_preset(Preset::FoundryLocal, "openai-2"));
        c.assistant.active = "openai-2".into();
        c.assistant.web.enabled = true;
        c.assistant.web.engine = SearchEngine::Searxng;
        c.assistant.web.searxng_auth = SearxngAuth::Basic;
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
            "[[assistant.providers]]",
            "[assistant.providers.prices]",
            "[assistant.web]",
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
        assert!(text.contains("keys = \"copilot\""));
        assert!(text.contains("press = \"hold\""));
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
        let text = "[ui]\ntheme = \"explode\"\n[hotkeys]\nhook_fallback = true\n\
                    [speech]\nsilence_ms = \"lang\"\nsend_after_ms = 2000\n";
        let (c, problems) = Config::from_toml(text);
        assert_eq!(c.ui.theme, Ui::default().theme);
        assert!(c.hotkeys.hook_fallback);
        assert_eq!(c.speech.silence_ms, 600);
        assert_eq!(c.speech.send_after_ms, 2000);
        let keys: Vec<_> = problems.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["speech.silence_ms", "ui.theme"]);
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
    fn schema_3_shortcuts_move_to_their_apps() {
        let load = |text: &str| {
            let (c, problems) = Config::from_toml(text);
            assert!(problems.is_empty(), "{problems:?}");
            c
        };
        let tap = |k: &str| Shortcut::new(k, Press::Tap);
        let hold = |k: &str| Shortcut::new(k, Press::Hold);

        // The old defaults written out give the new defaults.
        let c = load("schema_version = 3\n[hotkeys]\ncopilot_key = true\ntap_action = \"circle\"\n\
                      hold_action = \"assistant\"\nhook_fallback = true\nextra_hotkey = \"\"\n\
                      extra_hotkey_action = \"copilot\"\n[launcher]\nhotkey = \"Alt+Leertaste\"\n");
        assert_eq!(c.assistant.shortcuts, [Shortcut::copilot(Press::Hold)]);
        assert_eq!(c.circle.shortcuts, [Shortcut::copilot(Press::Tap)]);
        assert_eq!(c.launcher.shortcuts, [tap("Alt+Leertaste")]);
        assert!(c.hotkeys.hook_fallback, "the hook setting stays");

        // Without a Copilot key, the extra shortcut "like the Copilot key" takes its place.
        let c = load("[hotkeys]\ncopilot_key = false\nextra_hotkey = \"Strg+Alt+Leertaste\"\n");
        assert_eq!(c.assistant.shortcuts, [hold("Strg+Alt+Leertaste")]);
        assert_eq!(c.circle.shortcuts, [tap("Strg+Alt+Leertaste")]);
        assert_eq!(c.launcher.shortcuts, Launcher::default().shortcuts, "untouched");

        // Both actions on one app: once, held; the other app gets nothing.
        let c = load("[hotkeys]\ntap_action = \"assistant\"\nhold_action = \"assistant\"\n\
                      extra_hotkey = \"Strg+Alt+K\"\nextra_hotkey_action = \"circle\"\n");
        assert_eq!(c.assistant.shortcuts, [Shortcut::copilot(Press::Hold)]);
        assert_eq!(c.circle.shortcuts, [tap("Strg+Alt+K")]);

        let c = load("[hotkeys]\ntap_action = \"none\"\nextra_hotkey = \"Strg+Alt+K\"\n\
                      extra_hotkey_action = \"assistant\"\n[launcher]\nhotkey = \"\"\n");
        assert_eq!(c.assistant.shortcuts, [Shortcut::copilot(Press::Hold), hold("Strg+Alt+K")]);
        assert!(c.circle.shortcuts.is_empty());
        assert!(c.launcher.shortcuts.is_empty(), "an empty shortcut stays off");

        // A list in the new place wins; the old keys are dropped either way.
        let c = load("[hotkeys]\ncopilot_key = false\n[circle]\nshortcuts = [{ keys = \"F9\", press = \"tap\" }]\n");
        assert_eq!(c.circle.shortcuts, [tap("F9")]);
        assert!(c.assistant.shortcuts.is_empty());
        assert!(!c.to_toml().contains("copilot_key"));
        assert!(!c.to_toml().contains("hotkey ="));
    }

    #[test]
    fn the_launcher_has_its_own_section() {
        let (c, problems) = Config::from_toml("");
        assert!(problems.is_empty());
        assert!(c.launcher.enabled && c.launcher.notes);
        assert!(crate::hotkey::Chord::parse(&c.launcher.shortcuts[0].keys).is_ok());
        let (c, problems) =
            Config::from_toml("[launcher]\nhotkey = \"Strg+Leertaste\"\nfiles = false\nenabled = 3\n");
        assert_eq!(c.launcher.shortcuts, [Shortcut::new("Strg+Leertaste", Press::Tap)]);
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
        let mut p = Provider::default();
        assert_eq!(p.effective_vision_model(), DEFAULT_MODEL);
        p.vision_model = "x/y".into();
        assert_eq!(p.effective_vision_model(), "x/y");
        let p = Provider::new(AiService::Anthropic, "anthropic");
        assert_eq!(p.chat_model(), DEFAULT_ANTHROPIC_MODEL);
        assert_eq!(p.effective_vision_model(), DEFAULT_ANTHROPIC_MODEL);
        let mut p = Provider::new(AiService::OpenAi, "openai");
        p.model = " gpt-x ".into();
        assert_eq!((p.chat_model(), p.effective_vision_model()), ("gpt-x", "gpt-x"));
        let p = Provider::from_preset(Preset::FoundryLocal, "openai-2");
        assert_eq!(p.kind, AiService::OpenAi, "a local server is an OpenAI-compatible entry");
        assert_eq!((p.chat_model(), p.base_url.as_str()), (FOUNDRY_MODEL, "http://127.0.0.1:5273/v1"));
        assert_eq!(p.local_server(), LocalServer::Foundry);
        assert!(!p.kind.needs_key() && p.kind.has_base_url());
        let other = Provider {
            local_server: LocalServer::Foundry,
            ..Provider::default()
        };
        assert_eq!(other.local_server(), LocalServer::None, "only compatible services start one");
    }

    #[test]
    fn files_from_before_the_service_choice_stay_on_openrouter() {
        let text = "[assistant]\nmodel = \"x/y\"\nreasoning_effort = \"high\"\n\
                    [assistant.provider]\nzdr = true\n";
        let (c, problems) = Config::from_toml(text);
        assert!(problems.is_empty(), "{problems:?}");
        let p = c.assistant.active_provider().unwrap();
        assert_eq!((p.id.as_str(), p.kind, p.chat_model()), ("openrouter", AiService::OpenRouter, "x/y"));
        assert_eq!(c.assistant.providers.len(), 1, "no unused services");
        assert!(c.assistant.provider.zdr);
        assert_eq!(c.assistant.reasoning_effort, ReasoningEffort::High);
        assert!(!c.assistant.extended_metadata);
    }

    /// A file of schema 1 as version 1 wrote it: every table present, the
    /// compatible service chosen.
    const SCHEMA_1: &str = "schema_version = 1\n\
        [assistant]\nservice = \"openai\"\nmodel = \"deepseek/deepseek-v4.1-flash\"\n\
        vision_model = \"x/vision\"\nreasoning_effort = \"low\"\n\
        [assistant.provider]\ndata_collection = \"deny\"\nzdr = false\n\
        [assistant.openai]\nbase_url = \"http://localhost:1234/v1\"\nmodel = \"qwen3-8b\"\nvision_model = \"\"\n\
        [assistant.openai.prices]\ninput = \"0,5\"\noutput = \"\"\ncached_input = \"\"\n\
        [assistant.anthropic]\nmodel = \"claude-opus-5-6\"\nvision_model = \"\"\n\
        [assistant.anthropic.prices]\ninput = \"\"\noutput = \"\"\ncached_input = \"\"\n";

    #[test]
    fn a_single_service_becomes_the_provider_list() {
        let (c, problems) = Config::from_toml(SCHEMA_1);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.schema_version, SCHEMA_VERSION);
        let a = &c.assistant;
        let ids: Vec<&str> = a.providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["openrouter", "openai"], "Anthropic was never set up");
        assert_eq!(a.active, "openai");
        let local = a.active_provider().unwrap();
        assert_eq!(
            (local.name.as_str(), local.kind, local.base_url.as_str(), local.chat_model()),
            ("LM Studio", AiService::OpenAi, "http://localhost:1234/v1", "qwen3-8b")
        );
        assert_eq!(local.prices.input, "0,5");
        assert_eq!(a.providers[0].vision_model(), "x/vision", "OpenRouter keeps its image model");

        // Saved again, the new shape loads as it is.
        let (again, problems) = Config::from_toml(&c.to_toml());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(again, c);
        assert!(!c.to_toml().contains("service ="));

        // Anthropic chosen: its entry comes along even with default values.
        let text = SCHEMA_1.replace("service = \"openai\"", "service = \"anthropic\"");
        let (c, _) = Config::from_toml(&text);
        let ids: Vec<&str> = c.assistant.providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["openrouter", "openai", "anthropic"]);
        assert_eq!(c.assistant.active_provider().unwrap().chat_model(), DEFAULT_ANTHROPIC_MODEL);
    }

    #[test]
    fn new_provider_ids_reuse_the_kind_name_first() {
        let taken = ["openrouter", "openai", "openai-2"];
        assert_eq!(new_provider_id(AiService::Anthropic, taken.iter().copied()), "anthropic");
        assert_eq!(new_provider_id(AiService::OpenAi, taken.iter().copied()), "openai-3");
        assert_eq!(new_provider_id(AiService::OpenRouter, taken.iter().copied()), "openrouter-2");
    }

    #[test]
    fn an_unknown_active_id_falls_back_to_the_first_provider() {
        let mut a = Assistant {
            active: "gone".into(),
            ..Assistant::default()
        };
        assert_eq!(a.active_provider().unwrap().id, "openrouter");
        a.providers.clear();
        assert!(a.active_provider().is_none());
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
        assert!(Provider::default().user_prices().is_none(), "OpenRouter reports its prices");
        let p = Provider::new(AiService::Anthropic, "anthropic");
        assert_eq!(p.user_prices(), Some(&Prices::default()));
        assert!(Provider::from_preset(Preset::FoundryLocal, "x").user_prices().is_none());
        assert!(Provider::from_preset(Preset::LmStudio, "x").user_prices().is_some());
    }

    #[test]
    fn choices_expose_toml_names_and_labels() {
        assert_eq!(Press::ALL.len(), 2);
        assert_eq!(Press::Hold.as_str(), "hold");
        assert_eq!(Theme::Dark.label(), "Dunkel");
        assert_eq!(ReasoningEffort::XHigh.as_str(), "xhigh");
        assert_eq!(UiLanguage::En.as_str(), "en");
        let _en = crate::i18n::scoped(Lang::En);
        assert_eq!(Theme::Dark.label(), "Dark");
        assert_eq!(Press::Tap.to_string(), "Tap");
        assert_eq!(
            UiLanguage::De.label(),
            "Deutsch",
            "language names stay in their own language"
        );
    }

    #[test]
    fn every_choice_is_registered_with_labels_in_both_languages() {
        let names = [
            "Press",
            "AiService",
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
            "SearchEngine",
            "SearxngAuth",
            "LocalServer",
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
