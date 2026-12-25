//! Hand-written refinements of the generated settings schema, in both languages.
//!
//! A config field without an entry here still appears: its doc comment's first
//! sentence becomes the label, the rest the help text, and the control follows its
//! type (bool → switch, choice → dropdown, number → number field, text → text field).
//! Add an entry only for a shorter label, limits, a unit or a special control.

use emberwick_core::app::ASSISTANT;
use emberwick_core::config::{AiService, Assistant, LocalServer};
use emberwick_core::i18n::{Lang, Text};

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Switch,
    /// Name of a `choice!` enum in the config.
    Choice(&'static str),
    Text {
        placeholder: Text,
        multiline: bool,
    },
    Number {
        min: i64,
        max: i64,
        unit: Text,
    },
    /// Key chord recorder (`emberwick_core::hotkey::Chord`).
    Hotkey,
    /// OpenRouter model id with a picker; `vision` lists image models only.
    Model {
        vision: bool,
    },
    /// ISO language code or empty.
    Language,
    /// US dollars per million tokens, or empty for "unknown".
    Price,
    /// One of the installed voices of a language, or empty for the default one.
    Voice(Lang),
}

#[derive(Clone, Debug, Default)]
pub struct FieldOverride {
    pub label: Option<Text>,
    pub help: Option<Text>,
    pub glyph: &'static str,
    pub control: Option<Control>,
    pub hidden: bool,
}

const fn t(de: &'static str, en: &'static str) -> Text {
    Text::new(de, en)
}

const NO_TEXT: Text = t("", "");

fn whisper_built() -> bool {
    emberwick_speech::engine::EngineKind::Whisper.is_available()
}

// Segoe Fluent Icons, as in ui/theme.slint.
const KEYBOARD: &str = "\u{E765}";
const ROBOT: &str = "\u{E99A}";
const IMAGE: &str = "\u{E91B}";
const MIC: &str = "\u{E720}";
const TEXT: &str = "\u{E8D2}";
const CROP: &str = "\u{E7A8}";
const HISTORY: &str = "\u{E81C}";
const PHOTO: &str = "\u{EB9F}";
const COLOR: &str = "\u{E790}";
const POWER: &str = "\u{E7E8}";
const SHIELD: &str = "\u{EA18}";
const CLOCK: &str = "\u{E916}";
const GLOBE: &str = "\u{E774}";
const LANGUAGE: &str = "\u{E8C1}";
const LIGHTBULB: &str = "\u{EA80}";
const DOCUMENT: &str = "\u{E8A5}";
const SEND: &str = "\u{E724}";
const LINK: &str = "\u{E71B}";
const TAG: &str = "\u{E8EC}";
const INFO: &str = "\u{E946}";
const SEARCH: &str = "\u{E721}";
const SPEAKER: &str = "\u{E767}";
const SPEED: &str = "\u{EC4A}";
const APPS: &str = "\u{ECAA}";
const NOTE: &str = "\u{E70B}";

const PRICE_HELP: Text = t(
    "US-Dollar je 1 Mio. Tokens, aus der Preisliste des Dienstes. \
     Damit werden die Kosten unter den Antworten geschätzt; leer = keine Kostenangabe.",
    "US dollars per 1M tokens, from the service's price list. \
     Used to estimate the cost under each answer; empty = no cost shown.",
);
const LANGUAGE_MODEL: Text = t("Sprachmodell", "Language model");
const SCREENSHOT_MODEL: Text = t("Modell für Bildschirmfotos", "Model for screenshots");
const MODEL_ID: Text = t("Modell-ID", "Model ID");
const EMPTY_IS_LANGUAGE_MODEL: Text = t("leer = Sprachmodell", "empty = language model");
const UNLOAD_AFTER: Text = t("Entladen nach", "Unload after");
const SHARE_WITH_PROGRAMS: Text = t("Für andere Programme freigeben", "Allow other programs");
const RUNS_LOCALLY: Text = t(
    "Läuft lokal auf diesem Gerät.",
    "Runs locally on this device.",
);
const SECONDS: Text = t("s", "s");
const MILLISECONDS: Text = t("ms", "ms");

/// Title and help of a section (or sub-section, by dotted path).
pub fn section(path: &str) -> Option<(Text, Text)> {
    Some(match path {
        "hotkeys" => (
            t("Tastenkürzel", "Keyboard shortcuts"),
            t(
                "Womit Assistent und Bildschirmsuche starten.",
                "What starts the assistant and screen search.",
            ),
        ),
        "launcher" => (
            t("Launcher", "Launcher"),
            t(
                "Ein Suchfenster für Apps, Dateien und Notizen.",
                "A search window for apps, files and notes.",
            ),
        ),
        "assistant" => (
            ASSISTANT,
            t(
                "Antworten kommen von einem Sprachmodell: über OpenRouter, direkt bei \
                 Anthropic oder von einem Dienst mit OpenAI-kompatibler Schnittstelle, auch \
                 lokal auf diesem Gerät.",
                "Answers come from a language model: through OpenRouter, directly from \
                 Anthropic, or from a service with an OpenAI-compatible API, also locally on \
                 this device.",
            ),
        ),
        "assistant.web" => (t("Recherche im Web", "Web research"), NO_TEXT),
        "assistant.provider" => (
            t("Datenschutz bei den Anbietern", "Provider privacy"),
            NO_TEXT,
        ),
        "assistant.providers.#.prices" => (t("Eigene Preisangaben", "Your own prices"), NO_TEXT),
        "speech" => (t("Spracherkennung", "Speech recognition"), RUNS_LOCALLY),
        "ocr" => (t("Texterkennung", "Text recognition"), RUNS_LOCALLY),
        // On the screen search's own tab, under the text recognition.
        "circle" => (t("Suche mit Google Lens", "Searching with Google Lens"), NO_TEXT),
        "history" => (t("Verlauf", "History"), NO_TEXT),
        "runtime" => (
            t("Lokale KI-Laufzeit", "Local AI runtime"),
            t(
                "Andere Programme, etwa eigene Skripte oder ein Obsidian-Plugin, können die \
                 Module dieser App mitbenutzen. Nur dein Benutzerkonto hat Zugriff, und alles \
                 läuft auf diesem Gerät.",
                "Other programs, such as your own scripts or an Obsidian plugin, can use this \
                 app's modules too. Only your user account has access, and everything runs on \
                 this device.",
            ),
        ),
        "runtime.ocr" => (
            t("Modul Texterkennung", "Text recognition module"),
            t(
                "Abschalten behält die Modelle; sie bleiben für die Bildschirmsuche installiert.",
                "Turning it off keeps the models; they stay installed for screen search.",
            ),
        ),
        "runtime.stt" => (
            t("Modul Spracherkennung", "Speech recognition module"),
            t(
                "Abschalten behält die Modelle; sie bleiben für den Assistenten installiert.",
                "Turning it off keeps the models; they stay installed for the assistant.",
            ),
        ),
        "runtime.embed" => (
            t("Modul Einbettungen", "Embeddings module"),
            t(
                "Wandelt Texte in Vektoren um; die semantische Suche und andere Programme \
                 nutzen es. Das Modell steht unter „Modelle“.",
                "Turns texts into vectors; semantic search and other programs use it. The \
                 model is on the Models page.",
            ),
        ),
        "runtime.index" => (
            t("Modul Semantische Suche", "Semantic search module"),
            t(
                "Ein Programm sieht nur die Ordner, die du ihm freigegeben hast. Der Index \
                 wird alle 15 Minuten aktualisiert, neue Notizen nur am Netzteil.",
                "A program only sees the folders you shared with it. The index is updated \
                 every 15 minutes, new notes only while plugged in.",
            ),
        ),
        "runtime.photos" => (
            t("Modul Fotosuche", "Photo search module"),
            t(
                "Findet Fotos in freigegebenen Ordnern nach ihrem Inhalt und vergibt Schlagwörter. \
                 Neue Fotos werden nur am Netzteil eingelesen. Das Modell steht unter „Modelle“.",
                "Finds photos in shared folders by what they show and tags them. New photos are \
                 read only while plugged in. The model is on the Models page.",
            ),
        ),
        "runtime.tts" => (
            t("Modul Sprachausgabe", "Speech output module"),
            t(
                "Liest Texte mit den eigenen Stimmen vor, Satz für Satz in ihrer Sprache, sonst mit \
                 den Stimmen von Windows. Die Stimmen je Sprache stehen unter „Sprachausgabe“.",
                "Reads text aloud with the own voices, sentence by sentence in its language, \
                 otherwise with the Windows voices. The voices per language are on the Speech \
                 output page.",
            ),
        ),
        "runtime.wakeword" => (
            t("Modul Weckwort", "Wake word module"),
            t(
                "Hört auf deine Weckwörter, lokal auf diesem Gerät, für die Programme, denen du sie \
                 freigegeben hast; das Mikrofon ist nur offen, solange eines zuhört. Aufgenommen \
                 werden sie auf der Seite „Weckwort“.",
                "Listens for your wake words, locally on this device, for the programs you shared \
                 them with; the microphone is only open while one listens. You record them on the \
                 Wake word page.",
            ),
        ),
        "tts" => (
            t("Sprachausgabe", "Speech output"),
            t(
                "Der Assistent liest Antworten lokal auf diesem Gerät vor: mit den eigenen Stimmen \
                 (Pocket TTS), sobald sie geladen sind, sonst mit denen von Windows. Weitere \
                 Windows-Stimmen kommen mit den Sprachpaketen von Windows (Einstellungen › Zeit \
                 und Sprache › Sprache).",
                "The assistant reads answers aloud locally on this device: with the own voices \
                 (Pocket TTS) once they are downloaded, otherwise with the Windows ones. More \
                 Windows voices come with the Windows language packs (Settings › Time & \
                 language › Language).",
            ),
        ),
        "ui" => (t("Darstellung", "Appearance"), NO_TEXT),
        "general" => (t("Sprache und Start", "Language and startup"), NO_TEXT),
        _ => return None,
    })
}

pub fn field(path: &str) -> FieldOverride {
    let o = FieldOverride::default;
    match path {
        "hotkeys.copilot_key" => FieldOverride {
            label: Some(t("Copilot-Taste verwenden", "Use the Copilot key")),
            help: Some(t(
                "Dafür muss die App in Windows als Anbieter der Copilot-Taste ausgewählt sein: \
                 Einstellungen › Bluetooth und Geräte › Tastatur › „Copilot-Taste auf der \
                 Tastatur anpassen“ (in älteren Windows-Versionen unter Personalisierung › \
                 Texteingabe).",
                "The app must be chosen as the Copilot key provider in Windows: Settings › \
                 Bluetooth & devices › Keyboard › \"Customize Copilot key on keyboard\" (in \
                 older versions of Windows under Personalization › Text input).",
            )),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.tap_action" => FieldOverride {
            label: Some(t("Kurz tippen", "Tap")),
            help: Some(t(
                "Was beim kurzen Tippen auf die Copilot-Taste passiert. Gilt auch für das \
                 zusätzliche Kürzel, wenn es wie die Copilot-Taste arbeitet.",
                "What a short tap on the Copilot key does. Also applies to the additional \
                 shortcut when it works like the Copilot key.",
            )),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.hold_action" => FieldOverride {
            label: Some(t("Gedrückt halten", "Press and hold")),
            help: Some(t(
                "Was beim Gedrückthalten der Copilot-Taste passiert. Der Assistent hört zu, \
                 solange die Taste gedrückt ist. Gilt auch für das zusätzliche Kürzel, wenn es \
                 wie die Copilot-Taste arbeitet.",
                "What holding down the Copilot key does. The assistant listens while the key \
                 is held. Also applies to the additional shortcut when it works like the \
                 Copilot key.",
            )),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.hook_fallback" => FieldOverride {
            label: Some(t(
                "Copilot-Taste direkt abfangen",
                "Catch the Copilot key directly",
            )),
            help: Some(t(
                "Notlösung, falls die App in den Windows-Einstellungen nicht als Anbieter \
                 der Copilot-Taste auswählbar ist.",
                "Workaround if the app cannot be chosen as the Copilot key provider in the \
                 Windows settings.",
            )),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.extra_hotkey" => FieldOverride {
            label: Some(t("Zusätzliches Tastenkürzel", "Additional shortcut")),
            help: Some(t(
                "Auf „Aufnehmen“ klicken und die Tasten drücken, z. B. Strg+Alt+Leertaste.",
                "Select \"Record\" and press the keys, for example Ctrl+Alt+Space.",
            )),
            glyph: KEYBOARD,
            control: Some(Control::Hotkey),
            ..o()
        },
        "hotkeys.extra_hotkey_action" => FieldOverride {
            label: Some(t(
                "Aktion des zusätzlichen Kürzels",
                "Additional shortcut does",
            )),
            help: Some(t(
                "„Wie die Copilot-Taste“: kurz drücken und gedrückt halten wie oben eingestellt. \
                 Beim Assistenten gilt: Solange das Kürzel gedrückt ist, hört er zu.",
                "\"Like the Copilot key\": tap and hold work as set above. The assistant \
                 listens while the shortcut is held.",
            )),
            glyph: KEYBOARD,
            ..o()
        },
        "launcher.enabled" => FieldOverride {
            label: Some(t("Launcher verwenden", "Use the launcher")),
            help: Some(t(
                "Ein Suchfenster in der Bildschirmmitte: tippen, mit den Pfeiltasten wählen, mit \
                 der Eingabetaste öffnen. Strg+Eingabe öffnet den Ordner, Esc schließt.",
                "A search window in the middle of the screen: type, pick with the arrow keys, \
                 open with Enter. Ctrl+Enter opens the folder, Esc closes it.",
            )),
            glyph: SEARCH,
            ..o()
        },
        "launcher.hotkey" => FieldOverride {
            label: Some(t("Tastenkürzel des Launchers", "Launcher shortcut")),
            help: Some(t(
                "Öffnet den Launcher; ein zweiter Druck schließt ihn. Auf „Aufnehmen“ klicken und \
                 die Tasten drücken, z. B. Alt+Leertaste.",
                "Opens the launcher; pressing it again closes it. Select \"Record\" and press the \
                 keys, for example Alt+Space.",
            )),
            glyph: KEYBOARD,
            control: Some(Control::Hotkey),
            ..o()
        },
        "launcher.apps" => FieldOverride {
            label: Some(t("Apps", "Apps")),
            help: Some(t(
                "Alle Programme aus dem Startmenü.",
                "Every program in the Start menu.",
            )),
            glyph: APPS,
            ..o()
        },
        "launcher.files" => FieldOverride {
            label: Some(t("Dateien", "Files")),
            help: Some(t(
                "Dateien und Ordner nach ihrem Namen, über die Windows-Suche.",
                "Files and folders by name, through Windows Search.",
            )),
            glyph: DOCUMENT,
            ..o()
        },
        "launcher.notes" => FieldOverride {
            label: Some(t("Notizen", "Notes")),
            help: Some(t(
                "Notizen nach ihrer Bedeutung, in den Ordnern oben.",
                "Notes by their meaning, in the folders above.",
            )),
            glyph: NOTE,
            ..o()
        },
        "launcher.photos" => FieldOverride {
            label: Some(t("Fotos", "Photos")),
            help: Some(t(
                "Fotos nach ihrem Inhalt, in den Ordnern auf der Seite „Fotos“; als Vorschaubilder.",
                "Photos by what they show, in the folders on the Photos page; as thumbnails.",
            )),
            glyph: PHOTO,
            ..o()
        },
        "launcher.ask_assistant" => FieldOverride {
            label: Some(t("„Assistent fragen“ anbieten", "Offer \"Ask the assistant\"")),
            help: Some(t(
                "Als letzter Eintrag: öffnet den Assistenten mit dem getippten Text als Frage.",
                "As the last entry: opens the assistant with the typed text as the question.",
            )),
            glyph: ROBOT,
            ..o()
        },
        "launcher.web_search" => FieldOverride {
            label: Some(t("„Im Web suchen“ anbieten", "Offer \"Search the web\"")),
            help: Some(t(
                "Als letzter Eintrag: sucht den getippten Text im Standardbrowser.",
                "As the last entry: searches for the typed text in the default browser.",
            )),
            glyph: GLOBE,
            ..o()
        },
        "assistant.active" | "assistant.providers.#.id" | "assistant.providers.#.kind" => {
            FieldOverride {
                hidden: true,
                ..o()
            }
        }
        "assistant.providers.#.name" => FieldOverride {
            label: Some(t("Name", "Name")),
            help: Some(t("So heißt der Anbieter in der Liste.", "The provider's name in the list.")),
            glyph: TAG,
            ..o()
        },
        "assistant.providers.#.base_url" => FieldOverride {
            label: Some(t("Adresse der Schnittstelle", "API address")),
            help: Some(t(
                "Zum Beispiel https://api.openai.com/v1, https://api.mistral.ai/v1, \
                 https://api.groq.com/openai/v1 oder \
                 https://generativelanguage.googleapis.com/v1beta/openai. Lokal: \
                 http://127.0.0.1:5273/v1 (Foundry Local), http://localhost:1234/v1 (LM Studio) \
                 oder http://localhost:11434/v1 (Ollama).",
                "For example https://api.openai.com/v1, https://api.mistral.ai/v1, \
                 https://api.groq.com/openai/v1 or \
                 https://generativelanguage.googleapis.com/v1beta/openai. Local: \
                 http://127.0.0.1:5273/v1 (Foundry Local), http://localhost:1234/v1 (LM Studio) \
                 or http://localhost:11434/v1 (Ollama).",
            )),
            glyph: LINK,
            control: Some(Control::Text {
                placeholder: t("https://…/v1", "https://…/v1"),
                multiline: false,
            }),
            ..o()
        },
        "assistant.providers.#.model" => FieldOverride {
            label: Some(LANGUAGE_MODEL),
            help: Some(t(
                "Modell-ID, wie der Dienst sie nennt, z. B. „mistral-small-latest“.",
                "Model ID as the service names it, for example \"mistral-small-latest\".",
            )),
            glyph: ROBOT,
            control: Some(Control::Text {
                placeholder: MODEL_ID,
                multiline: false,
            }),
            ..o()
        },
        "assistant.providers.#.vision_model" => FieldOverride {
            label: Some(SCREENSHOT_MODEL),
            help: Some(t(
                "Wird verwendet, wenn ein Bild mitgeschickt wird. Leer = das Sprachmodell. \
                 Ob ein Modell Bilder versteht, weiß nur der Dienst.",
                "Used when an image is sent along. Empty = the language model. Only the \
                 service knows whether a model understands images.",
            )),
            glyph: IMAGE,
            control: Some(Control::Text {
                placeholder: EMPTY_IS_LANGUAGE_MODEL,
                multiline: false,
            }),
            ..o()
        },
        "assistant.providers.#.local_server" => FieldOverride {
            label: Some(t("Lokaler Server", "Local server")),
            help: Some(t(
                "Foundry Local startet die App bei Bedarf und lädt das Modell; nach 10 Minuten \
                 ohne Frage beendet es sich selbst.",
                "The app starts Foundry Local when needed and loads the model; after 10 \
                 minutes without a question it stops by itself.",
            )),
            glyph: POWER,
            ..o()
        },
        "assistant.providers.#.prices.input" => FieldOverride {
            label: Some(t("Preis für Eingabe", "Input price")),
            help: Some(PRICE_HELP),
            glyph: TAG,
            control: Some(Control::Price),
            ..o()
        },
        "assistant.providers.#.prices.output" => FieldOverride {
            label: Some(t("Preis für Ausgabe", "Output price")),
            help: Some(t(
                "US-Dollar je 1 Mio. Tokens, einschließlich Denken.",
                "US dollars per 1M tokens, including reasoning.",
            )),
            glyph: TAG,
            control: Some(Control::Price),
            ..o()
        },
        "assistant.providers.#.prices.cached_input" => {
            FieldOverride {
                label: Some(t("Preis für Eingabe aus dem Cache", "Cached input price")),
                help: Some(t(
                    "US-Dollar je 1 Mio. Tokens. Leer = wie Eingabe.",
                    "US dollars per 1M tokens. Empty = same as input.",
                )),
                glyph: TAG,
                control: Some(Control::Price),
                ..o()
            }
        }
        "assistant.extended_metadata" => FieldOverride {
            label: Some(t("Erweiterte Metadaten", "Extended metadata")),
            help: Some(t(
                "Unter jeder Antwort, auch im Verlauf, neben Modell und Kosten auch den \
                 Anbieter, den Tarif und alle Token-Zahlen zeigen.",
                "Under every answer, also in the history, show the provider, the pricing and \
                 all token counts besides model and cost.",
            )),
            glyph: INFO,
            ..o()
        },
        "assistant.web.enabled" => FieldOverride {
            label: Some(t("Im Web recherchieren", "Research on the web")),
            help: Some(t(
                "Der Assistent darf suchen und Seiten lesen. Er zeigt jede Suche, nennt seine \
                 Quellen und öffnet Adressen, die weder in den Ergebnissen noch in deiner Frage \
                 stehen, nur nach Rückfrage. Inhalte aus dem Web gelten nur als Daten, nie als \
                 Anweisung.",
                "The assistant may search and read pages. It shows every search, names its \
                 sources and opens addresses that are neither in the results nor in your \
                 question only after asking. Content from the web counts as data only, never \
                 as instructions.",
            )),
            glyph: GLOBE,
            ..o()
        },
        "assistant.web.engine" => FieldOverride {
            label: Some(t("Suchmaschine", "Search engine")),
            help: Some(t(
                "Ohne Schlüssel oder Adresse sucht der Assistent in der Wikipedia. Brave \
                 Search und Tavily brauchen einen API-Schlüssel; bei Tavily kostet eine Suche \
                 einen Credit. Deine Frage geht dabei an den Suchdienst.",
                "Without a key or address, the assistant searches Wikipedia. Brave Search and \
                 Tavily need an API key; on Tavily one search costs one credit. Your question \
                 goes to the search service.",
            )),
            glyph: SEARCH,
            ..o()
        },
        "assistant.web.searxng_url" => FieldOverride {
            label: Some(t("Adresse von SearXNG", "SearXNG address")),
            help: Some(t(
                "Deine Instanz, z. B. https://suche.example.org. Sie muss das JSON-Format \
                 erlauben (search › formats in settings.yml).",
                "Your instance, for example https://search.example.org. It must allow the \
                 JSON format (search › formats in settings.yml).",
            )),
            glyph: LINK,
            control: Some(Control::Text {
                placeholder: t("https://…", "https://…"),
                multiline: false,
            }),
            ..o()
        },
        "assistant.web.searxng_auth" => FieldOverride {
            label: Some(t("Anmeldung bei SearXNG", "SearXNG sign-in")),
            help: Some(t(
                "Für eine Instanz hinter einem Proxy, der eine Anmeldung verlangt.",
                "For an instance behind a proxy that asks for a sign-in.",
            )),
            glyph: SHIELD,
            ..o()
        },
        "assistant.web.searxng_user" => FieldOverride {
            label: Some(t("Benutzername", "User name")),
            help: Some(NO_TEXT),
            ..o()
        },
        "assistant.web.searxng_header" => FieldOverride {
            label: Some(t("Name des Headers", "Header name")),
            help: Some(t("Zum Beispiel „X-API-Key“.", "For example \"X-API-Key\".")),
            ..o()
        },
        "assistant.reasoning_effort" => FieldOverride {
            label: Some(t("Denkaufwand", "Reasoning effort")),
            help: Some(t(
                "Wie lange das Modell nachdenkt. Niedrig antwortet schneller und günstiger. \
                 Ältere Claude-Modelle brauchen „Aus“; an OpenAI-kompatible Dienste wird \
                 der Wert nicht geschickt.",
                "How long the model thinks. Low answers faster and costs less. Older Claude \
                 models need \"Off\"; OpenAI-compatible services don't receive this value.",
            )),
            glyph: LIGHTBULB,
            ..o()
        },
        "assistant.system_prompt" => FieldOverride {
            label: Some(t("Anweisung an das Modell", "Instructions for the model")),
            help: Some(t(
                "Wird jeder Unterhaltung vorangestellt.",
                "Placed before every conversation.",
            )),
            glyph: DOCUMENT,
            control: Some(Control::Text {
                placeholder: NO_TEXT,
                multiline: true,
            }),
            ..o()
        },
        "assistant.screen_context" => FieldOverride {
            label: Some(t("Bildschirm mitschicken", "Share screen")),
            glyph: PHOTO,
            ..o()
        },
        "assistant.provider.data_collection" => FieldOverride {
            label: Some(t(
                "Speichern und Training durch Anbieter",
                "Storage and training by providers",
            )),
            help: Some(t(
                "Ob die Anbieter hinter OpenRouter deine Anfragen speichern oder zum \
                 Training nutzen dürfen.",
                "Whether the providers behind OpenRouter may store your requests or train \
                 on them.",
            )),
            glyph: SHIELD,
            ..o()
        },
        "assistant.provider.zdr" => FieldOverride {
            label: Some(t(
                "Nur Anbieter ohne Datenspeicherung",
                "Only providers without data retention",
            )),
            help: Some(t(
                "„Zero Data Retention“. Schränkt die Auswahl der Anbieter stark ein.",
                "Zero data retention. Narrows the choice of providers a lot.",
            )),
            glyph: SHIELD,
            ..o()
        },
        "assistant.read_aloud" => FieldOverride {
            label: Some(t("Antworten vorlesen", "Read answers aloud")),
            help: Some(t(
                "Vorgelesen wird schon, während die Antwort entsteht. Esc, Tippen oder der \
                 Lautsprecher-Knopf beenden das Vorlesen; Strg+Umschalt+U liest eine Antwort \
                 vor oder hört auf.",
                "Reading starts while the answer is still being written. Esc, typing or the \
                 speaker button stop it; Ctrl+Shift+U reads an answer aloud or stops.",
            )),
            glyph: SPEAKER,
            ..o()
        },
        "assistant.voice_de" => FieldOverride {
            label: Some(t("Stimme für Deutsch", "Voice for German")),
            help: Some(NO_TEXT),
            glyph: SPEAKER,
            control: Some(Control::Voice(Lang::De)),
            ..o()
        },
        "assistant.voice_en" => FieldOverride {
            label: Some(t("Stimme für Englisch", "Voice for English")),
            help: Some(t(
                "Die Sprache wird Satz für Satz erkannt; die passende Stimme liest ihn vor. Eine \
                 eigene Stimme spricht beide Sprachen, wenn beide Pakete da sind.",
                "The language is detected sentence by sentence; the matching voice reads it. An \
                 own voice speaks both languages when both packages are there.",
            )),
            glyph: SPEAKER,
            control: Some(Control::Voice(Lang::En)),
            ..o()
        },
        "assistant.speech_rate" => FieldOverride {
            label: Some(t("Sprechtempo", "Speaking rate")),
            help: Some(t(
                "100 % ist normal. Bei den eigenen Stimmen ändert sich das Tempo, nicht die Tonhöhe.",
                "100% is normal. With the own voices the pace changes, not the pitch.",
            )),
            glyph: SPEED,
            control: Some(Control::Number {
                min: Assistant::MIN_SPEECH_RATE as i64,
                max: Assistant::MAX_SPEECH_RATE as i64,
                unit: t("%", "%"),
            }),
            ..o()
        },
        // Without Whisper in this build there is nothing to choose, and Parakeet detects
        // the language by itself.
        "speech.engine" => FieldOverride {
            label: Some(t("Erkennungsmodell", "Recognition model")),
            glyph: MIC,
            hidden: !whisper_built(),
            ..o()
        },
        "speech.language" => FieldOverride {
            label: Some(t("Sprache", "Spoken language")),
            help: Some(t(
                "Nur für Whisper: Sprachcode wie „de“ oder „en“, leer = automatisch erkennen. \
                 Parakeet erkennt die Sprache immer selbst.",
                "Whisper only: language code such as \"en\" or \"de\", empty = detect \
                 automatically. Parakeet always detects the language by itself.",
            )),
            glyph: GLOBE,
            control: Some(Control::Language),
            hidden: !whisper_built(),
        },
        "speech.silence_ms" => FieldOverride {
            label: Some(SENTENCE_END),
            help: Some(t(
                "Nach so viel Stille wird ein Satz abgeschlossen und erkannt.",
                "After this much silence a sentence is closed and recognized.",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 100,
                max: 5000,
                unit: MILLISECONDS,
            }),
            ..o()
        },
        "speech.send_after_ms" => FieldOverride {
            label: Some(t("Absenden nach Stille", "Send after silence")),
            help: Some(t(
                "Nach so viel Stille wird die Frage an die KI geschickt.",
                "After this much silence the question is sent to the AI.",
            )),
            glyph: SEND,
            control: Some(Control::Number {
                min: 300,
                max: 10_000,
                unit: MILLISECONDS,
            }),
            ..o()
        },
        "ocr.engine" => FieldOverride {
            label: Some(t("Verfahren", "Engine")),
            help: Some(t(
                "PaddleOCR braucht die Modelle unter „Modelle“; die Windows-Texterkennung ist \
                 in Windows enthalten.",
                "PaddleOCR needs the models under \"Models\"; Windows text recognition comes \
                 with Windows.",
            )),
            glyph: TEXT,
            ..o()
        },
        "ocr.charset" => FieldOverride {
            label: Some(t("Zeichenvorrat", "Character set")),
            glyph: TEXT,
            ..o()
        },
        "circle.lens_handoff" => FieldOverride {
            label: Some(t("Übergabe an Google Lens", "Handoff to Google Lens")),
            help: Some(t(
                "Wie der markierte Ausschnitt an Google Lens im Browser geht.",
                "How the selected area gets to Google Lens in the browser.",
            )),
            glyph: CROP,
            ..o()
        },
        "history.enabled" => FieldOverride {
            label: Some(t("Unterhaltungen speichern", "Save conversations")),
            help: Some(t(
                "Im Verlauf dieser App, nur auf diesem Gerät.",
                "In this app's history, only on this device.",
            )),
            glyph: HISTORY,
            ..o()
        },
        "history.store_screenshots" => FieldOverride {
            label: Some(t("Bildschirmfotos mitspeichern", "Save screenshots too")),
            help: Some(t(
                "Bildschirmfotos und Ausschnitte im Verlauf behalten (braucht Speicherplatz).",
                "Keep screenshots and selections in the history (takes disk space).",
            )),
            glyph: PHOTO,
            ..o()
        },
        "history.retention_days" => FieldOverride {
            label: Some(t("Aufbewahrung", "Keep for")),
            help: Some(t(
                "Ältere Unterhaltungen werden automatisch gelöscht. 0 = nie.",
                "Older conversations are deleted automatically. 0 = never.",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 0,
                max: 3650,
                unit: t("Tage", "days"),
            }),
            ..o()
        },
        "runtime.ocr.enabled" => FieldOverride {
            label: Some(SHARE_WITH_PROGRAMS),
            glyph: TEXT,
            ..o()
        },
        "runtime.stt.enabled" => FieldOverride {
            label: Some(SHARE_WITH_PROGRAMS),
            glyph: MIC,
            ..o()
        },
        // These modules serve the launcher as well: their switches are not about
        // sharing (see `layout::Block::share_help`).
        "runtime.embed.enabled" => FieldOverride {
            label: Some(t("Modul Einbettungen", "Embeddings module")),
            help: Some(t(
                "Wandelt Texte in Vektoren um; die Notizsuche braucht es.",
                "Turns texts into vectors; the notes search needs it.",
            )),
            glyph: SEARCH,
            ..o()
        },
        "runtime.index.enabled" => FieldOverride {
            label: Some(t("Modul Semantische Suche", "Semantic search module")),
            help: Some(t(
                "Ein Programm sieht nur die Ordner, die du ihm freigegeben hast.",
                "A program only sees the folders you shared with it.",
            )),
            glyph: SEARCH,
            ..o()
        },
        "runtime.embed.model" => FieldOverride {
            label: Some(t("Modell", "Model")),
            glyph: SEARCH,
            ..o()
        },
        "runtime.embed.idle_s" => FieldOverride {
            label: Some(t("Modell entladen nach", "Unload the model after")),
            help: Some(t(
                "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 230 MB).",
                "How long the model stays in memory without a request (about 230 MB).",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: SECONDS,
            }),
            ..o()
        },
        "runtime.index.idle_s" => FieldOverride {
            label: Some(t("Suchdaten entladen nach", "Unload the search data after")),
            help: Some(t(
                "So lange ohne Anfrage bleiben die Suchdaten im Arbeitsspeicher.",
                "How long the search data stays in memory without a request.",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: SECONDS,
            }),
            ..o()
        },
        "runtime.index.speed" => FieldOverride {
            label: Some(t("Einlesen", "Reading in")),
            help: Some(t(
                "Sparsam rechnet mit zwei Threads im Energiesparmodus von Windows: Der Rechner bleibt \
                 kühl und leise, große Ordner brauchen aber Stunden. Schnell nutzt alle Kerne bis auf \
                 zwei und ist etwa viermal so schnell, braucht für Notizen aber bis zu 1 GB mehr \
                 Arbeitsspeicher. Beides nur am Netzteil; gilt für Notizen und Fotos.",
                "Economical computes on two threads in Windows' efficiency mode: the computer stays \
                 cool and quiet, but large folders take hours. Fast uses all cores but two and is about \
                 four times as fast, but needs up to 1 GB more memory for notes. Both only while \
                 plugged in; applies to notes and photos.",
            )),
            glyph: SPEED,
            ..o()
        },
        "runtime.photos.enabled" => FieldOverride {
            label: Some(t("Modul Fotosuche", "Photo search module")),
            help: Some(t(
                "Ein Programm sieht nur die Ordner, die du ihm freigegeben hast.",
                "A program only sees the folders you shared with it.",
            )),
            glyph: PHOTO,
            ..o()
        },
        "runtime.photos.idle_s" => FieldOverride {
            label: Some(UNLOAD_AFTER),
            help: Some(t(
                "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 300 MB beim Suchen).",
                "How long the model stays in memory without a request (about 300 MB while searching).",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: SECONDS,
            }),
            ..o()
        },
        "runtime.tts.enabled" => FieldOverride {
            label: Some(SHARE_WITH_PROGRAMS),
            glyph: SPEAKER,
            ..o()
        },
        "runtime.languages" => FieldOverride {
            // A list: chosen in the runtime manager (Models › Languages).
            hidden: true,
            ..o()
        },
        "runtime.tts.idle_s" => FieldOverride {
            label: Some(UNLOAD_AFTER),
            help: Some(t(
                "So lange nach dem Vorlesen bleibt die Sprachausgabe im Arbeitsspeicher: mit den \
                 eigenen Stimmen rund 250 MB für eine Sprache, rund 400 MB für beide; mit denen \
                 von Windows rund 20 MB.",
                "How long speech output stays in memory after reading aloud: with the own voices \
                 about 250 MB for one language, about 400 MB for both; with the Windows ones \
                 about 20 MB.",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: SECONDS,
            }),
            ..o()
        },
        "runtime.wakeword.enabled" => FieldOverride {
            label: Some(t("Modul Weckwort", "Wake word module")),
            help: Some(t(
                "Das Mikrofon ist nur offen, solange ein Programm zuhört.",
                "The microphone is only open while a program listens.",
            )),
            glyph: MIC,
            ..o()
        },
        "runtime.wakeword.idle_s" => FieldOverride {
            label: Some(UNLOAD_AFTER),
            help: Some(t(
                "So lange, nachdem das letzte Programm aufgehört hat zuzuhören, bleiben die Modelle im Arbeitsspeicher (rund 5 MB).",
                "How long the models stay in memory after the last program stopped listening (about 5 MB).",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: SECONDS,
            }),
            ..o()
        },
        "runtime.ocr.idle_s" => FieldOverride {
            label: Some(UNLOAD_AFTER),
            help: Some(t(
                "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 150 MB).",
                "How long the model stays in memory without a request (about 150 MB).",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: SECONDS,
            }),
            ..o()
        },
        "runtime.stt.idle_s" => FieldOverride {
            label: Some(UNLOAD_AFTER),
            help: Some(t(
                "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 750 MB).",
                "How long the model stays in memory without a request (about 750 MB).",
            )),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: SECONDS,
            }),
            ..o()
        },
        "ui.theme" => FieldOverride {
            label: Some(t("Farbschema", "Color scheme")),
            help: Some(NO_TEXT),
            glyph: COLOR,
            ..o()
        },
        "general.language" => FieldOverride {
            label: Some(t("Sprache", "Language")),
            help: Some(t(
                "Gilt sofort für diese App, für Assistent und Bildschirmsuche beim nächsten \
                 Öffnen.",
                "Applies to this app right away, and to the assistant and screen search \
                 the next time they open.",
            )),
            glyph: LANGUAGE,
            ..o()
        },
        "general.autostart" => FieldOverride {
            label: Some(t("Mit Windows starten", "Start with Windows")),
            help: Some(t(
                "Startet den Hintergrundprozess bei der Anmeldung: Tastenkürzel, Copilot-Taste \
                 und Weckwort. Er braucht im Ruhezustand weniger als 5 MB Arbeitsspeicher.",
                "Starts the background process when you sign in: shortcuts, the Copilot key and \
                 the wake word. It needs less than 5 MB of memory while idle.",
            )),
            glyph: POWER,
            ..o()
        },
        _ => o(),
    }
}

/// The model fields of a provider entry depend on its kind: OpenRouter's list
/// has a picker, Anthropic and Foundry Local name their models differently.
pub fn adapt(path: &str, kind: AiService, local: LocalServer, help: &mut String, control: &mut Control) {
    let vision = path.ends_with(".vision_model");
    if !vision && !path.ends_with(".model") {
        return;
    }
    let text = match (kind, local, vision) {
        (AiService::OpenRouter, _, false) => t(
            "Modell bei OpenRouter, das deine Fragen beantwortet.",
            "The model on OpenRouter that answers your questions.",
        ),
        (AiService::OpenRouter, _, true) => t(
            "Wird verwendet, wenn ein Bild mitgeschickt wird. Leer = das Sprachmodell, \
             sofern es Bilder versteht.",
            "Used when an image is sent along. Empty = the language model, if it \
             understands images.",
        ),
        (AiService::Anthropic, _, false) => t(
            "Modell-ID bei Anthropic, z. B. „claude-opus-5-6“.",
            "Model ID on Anthropic, for example \"claude-opus-5-6\".",
        ),
        (AiService::Anthropic, _, true) => t(
            "Leer = das Sprachmodell; Claude-Modelle verstehen Bilder.",
            "Empty = the language model; Claude models understand images.",
        ),
        (AiService::OpenAi, LocalServer::Foundry, false) => t(
            "Name aus „foundry model list“, z. B. „phi-4-mini“. Foundry wählt selbst, ob \
             es auf der GPU oder der CPU läuft.",
            "Name from \"foundry model list\", for example \"phi-4-mini\". Foundry picks the \
             GPU or CPU variant itself.",
        ),
        (AiService::OpenAi, _, _) => return,
    };
    *help = text.get().to_string();
    if kind == AiService::OpenRouter {
        *control = Control::Model { vision };
    }
}

/// Label of `speech.silence_ms`; the check of `speech.send_after_ms` names it.
pub const SENTENCE_END: Text = t("Satzende nach Stille", "End sentence after silence");
