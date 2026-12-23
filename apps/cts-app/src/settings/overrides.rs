//! Hand-written refinements of the generated settings schema.
//!
//! A config field without an entry here still appears: its doc comment's first
//! sentence becomes the label, the rest the help text, and the control follows its
//! type (bool → switch, choice → dropdown, number → number field, text → text field).
//! Add an entry only for a shorter label, limits, a unit or a special control.

use cts_core::config::AiService;

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Switch,
    /// Name of a `choice!` enum in the config.
    Choice(&'static str),
    Text {
        placeholder: &'static str,
        multiline: bool,
    },
    Number {
        min: i64,
        max: i64,
        unit: &'static str,
    },
    /// Key chord recorder (`cts_core::hotkey::Chord`).
    Hotkey,
    /// OpenRouter model id with a picker; `vision` lists image models only.
    Model {
        vision: bool,
    },
    /// ISO language code or empty.
    Language,
    /// US dollars per million tokens, or empty for "unknown".
    Price,
}

#[derive(Clone, Debug, Default)]
pub struct FieldOverride {
    pub label: Option<&'static str>,
    pub help: Option<&'static str>,
    pub glyph: &'static str,
    pub control: Option<Control>,
    pub hidden: bool,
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
const LIGHTBULB: &str = "\u{EA80}";
const DOCUMENT: &str = "\u{E8A5}";
const SEND: &str = "\u{E724}";
const CLOUD: &str = "\u{E753}";
const LINK: &str = "\u{E71B}";
const TAG: &str = "\u{E8EC}";
const INFO: &str = "\u{E946}";

/// The service a setting belongs to, by its dotted path; such settings are
/// shown only while that service is chosen.
pub fn shown_for(path: &str) -> Option<AiService> {
    let under = |prefix: &str| path == prefix || path.starts_with(&format!("{prefix}."));
    if under("assistant.openrouter")
        || under("assistant.model")
        || under("assistant.vision_model")
        || under("assistant.provider")
    {
        Some(AiService::OpenRouter)
    } else if under("assistant.openai") {
        Some(AiService::OpenAi)
    } else if under("assistant.anthropic") {
        Some(AiService::Anthropic)
    } else {
        None
    }
}

const PRICE_HELP: &str = "US-Dollar je 1 Mio. Tokens, aus der Preisliste des Dienstes. \
    Damit werden die Kosten unter den Antworten geschätzt; leer = keine Kostenangabe.";

/// Title and help of a section (or sub-section, by dotted path).
pub fn section(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "hotkeys" => (
            "Tastenkürzel",
            "Womit Assistent und Circle to Search starten.",
        ),
        "assistant" => (
            "Assistent",
            "Antworten kommen von einem Sprachmodell, über OpenRouter, einen Dienst mit \
             OpenAI-kompatibler Schnittstelle oder direkt bei Anthropic.",
        ),
        "assistant.provider" => ("Datenschutz bei den Anbietern", ""),
        "assistant.openai" => ("OpenAI-kompatibler Dienst", ""),
        "assistant.anthropic" => ("Anthropic", ""),
        "assistant.openai.prices" | "assistant.anthropic.prices" => ("Eigene Preisangaben", ""),
        "speech" => ("Spracherkennung", "Läuft lokal auf diesem Gerät."),
        "ocr" => ("Texterkennung", "Läuft lokal auf diesem Gerät."),
        "circle" => ("Circle to Search", ""),
        "history" => ("Verlauf", ""),
        "runtime" => (
            "Lokale KI-Laufzeit",
            "Andere Programme, etwa eigene Skripte oder ein Obsidian-Plugin, können die \
             Module dieser App mitbenutzen. Nur dein Benutzerkonto hat Zugriff, und alles \
             läuft auf diesem Gerät.",
        ),
        "runtime.ocr" => (
            "Modul Texterkennung",
            "Abschalten behält die Modelle; sie bleiben für Circle to Search installiert.",
        ),
        "runtime.stt" => (
            "Modul Spracherkennung",
            "Abschalten behält die Modelle; sie bleiben für den Assistenten installiert.",
        ),
        "ui" => ("Darstellung", ""),
        "general" => ("Allgemein", ""),
        _ => return None,
    })
}

pub fn field(path: &str) -> FieldOverride {
    let o = FieldOverride::default;
    match path {
        "hotkeys.copilot_key" => FieldOverride {
            label: Some("Copilot-Taste verwenden"),
            help: Some(
                "Dafür muss die App in Windows als Anbieter der Copilot-Taste ausgewählt sein \
                 (Einstellungen › Personalisierung › Texteingabe).",
            ),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.tap_action" => FieldOverride {
            label: Some("Kurz tippen"),
            help: Some(
                "Was beim kurzen Tippen auf die Copilot-Taste passiert. Gilt auch für das \
                 zusätzliche Kürzel, wenn es wie die Copilot-Taste arbeitet.",
            ),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.hold_action" => FieldOverride {
            label: Some("Gedrückt halten"),
            help: Some(
                "Was beim Gedrückthalten der Copilot-Taste passiert. Der Assistent hört zu, \
                 solange die Taste gedrückt ist. Gilt auch für das zusätzliche Kürzel, wenn es \
                 wie die Copilot-Taste arbeitet.",
            ),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.hook_fallback" => FieldOverride {
            label: Some("Copilot-Taste direkt abfangen"),
            help: Some(
                "Notlösung, falls die App in den Windows-Einstellungen nicht als Anbieter \
                 der Copilot-Taste auswählbar ist.",
            ),
            glyph: KEYBOARD,
            ..o()
        },
        "hotkeys.extra_hotkey" => FieldOverride {
            label: Some("Zusätzliches Tastenkürzel"),
            help: Some("Auf „Aufnehmen“ klicken und die Tasten drücken, z. B. Strg+Alt+Leertaste."),
            glyph: KEYBOARD,
            control: Some(Control::Hotkey),
            ..o()
        },
        "hotkeys.extra_hotkey_action" => FieldOverride {
            label: Some("Aktion des zusätzlichen Kürzels"),
            help: Some(
                "„Wie die Copilot-Taste“: kurz drücken und gedrückt halten wie oben eingestellt. \
                 Beim Assistenten gilt: Solange das Kürzel gedrückt ist, hört er zu.",
            ),
            glyph: KEYBOARD,
            ..o()
        },
        "assistant.service" => FieldOverride {
            label: Some("KI-Dienst"),
            help: Some(
                "Wohin deine Fragen gehen. Jeder Dienst hat seinen eigenen API-Schlüssel \
                 und sein eigenes Modell.",
            ),
            glyph: CLOUD,
            ..o()
        },
        "assistant.openai.base_url" => FieldOverride {
            label: Some("Adresse der Schnittstelle"),
            help: Some(
                "Zum Beispiel https://api.openai.com/v1, https://api.mistral.ai/v1, \
                 https://api.groq.com/openai/v1 oder \
                 https://generativelanguage.googleapis.com/v1beta/openai. Lokal: \
                 http://localhost:1234/v1 (LM Studio) oder http://localhost:11434/v1 (Ollama).",
            ),
            glyph: LINK,
            control: Some(Control::Text {
                placeholder: "https://…/v1",
                multiline: false,
            }),
            ..o()
        },
        "assistant.openai.model" => FieldOverride {
            label: Some("Sprachmodell"),
            help: Some("Modell-ID, wie der Dienst sie nennt, z. B. „mistral-small-latest“."),
            glyph: ROBOT,
            control: Some(Control::Text {
                placeholder: "Modell-ID",
                multiline: false,
            }),
            ..o()
        },
        "assistant.openai.vision_model" => FieldOverride {
            label: Some("Modell für Bildschirmfotos"),
            help: Some(
                "Wird verwendet, wenn ein Bild mitgeschickt wird. Leer = das Sprachmodell. \
                 Ob ein Modell Bilder versteht, weiß nur der Dienst.",
            ),
            glyph: IMAGE,
            control: Some(Control::Text {
                placeholder: "leer = Sprachmodell",
                multiline: false,
            }),
            ..o()
        },
        "assistant.anthropic.model" => FieldOverride {
            label: Some("Sprachmodell"),
            help: Some("Modell-ID bei Anthropic, z. B. „claude-opus-5-6“."),
            glyph: ROBOT,
            control: Some(Control::Text {
                placeholder: "Modell-ID",
                multiline: false,
            }),
            ..o()
        },
        "assistant.anthropic.vision_model" => FieldOverride {
            label: Some("Modell für Bildschirmfotos"),
            help: Some("Leer = das Sprachmodell; Claude-Modelle verstehen Bilder."),
            glyph: IMAGE,
            control: Some(Control::Text {
                placeholder: "leer = Sprachmodell",
                multiline: false,
            }),
            ..o()
        },
        "assistant.openai.prices.input" | "assistant.anthropic.prices.input" => FieldOverride {
            label: Some("Preis für Eingabe"),
            help: Some(PRICE_HELP),
            glyph: TAG,
            control: Some(Control::Price),
            ..o()
        },
        "assistant.openai.prices.output" | "assistant.anthropic.prices.output" => FieldOverride {
            label: Some("Preis für Ausgabe"),
            help: Some("US-Dollar je 1 Mio. Tokens, einschließlich Denken."),
            glyph: TAG,
            control: Some(Control::Price),
            ..o()
        },
        "assistant.openai.prices.cached_input" | "assistant.anthropic.prices.cached_input" => {
            FieldOverride {
                label: Some("Preis für Eingabe aus dem Cache"),
                help: Some("US-Dollar je 1 Mio. Tokens. Leer = wie Eingabe."),
                glyph: TAG,
                control: Some(Control::Price),
                ..o()
            }
        }
        "assistant.extended_metadata" => FieldOverride {
            label: Some("Erweiterte Metadaten"),
            help: Some(
                "Unter jeder Antwort, auch im Verlauf, neben Modell und Kosten auch den \
                 Anbieter, den Tarif und alle Token-Zahlen zeigen.",
            ),
            glyph: INFO,
            ..o()
        },
        "assistant.model" => FieldOverride {
            label: Some("Sprachmodell"),
            help: Some("Modell bei OpenRouter, das deine Fragen beantwortet."),
            glyph: ROBOT,
            control: Some(Control::Model { vision: false }),
            ..o()
        },
        "assistant.vision_model" => FieldOverride {
            label: Some("Modell für Bildschirmfotos"),
            help: Some(
                "Wird verwendet, wenn ein Bild mitgeschickt wird. Leer = das Sprachmodell, \
                 sofern es Bilder versteht.",
            ),
            glyph: IMAGE,
            control: Some(Control::Model { vision: true }),
            ..o()
        },
        "assistant.reasoning_effort" => FieldOverride {
            label: Some("Denkaufwand"),
            help: Some(
                "Wie lange das Modell nachdenkt. Niedrig antwortet schneller und günstiger. \
                 Ältere Claude-Modelle brauchen „Aus“; an OpenAI-kompatible Dienste wird \
                 der Wert nicht geschickt.",
            ),
            glyph: LIGHTBULB,
            ..o()
        },
        "assistant.system_prompt" => FieldOverride {
            label: Some("Anweisung an das Modell"),
            help: Some("Wird jeder Unterhaltung vorangestellt."),
            glyph: DOCUMENT,
            control: Some(Control::Text {
                placeholder: "",
                multiline: true,
            }),
            ..o()
        },
        "assistant.screen_context" => FieldOverride {
            label: Some("Bildschirm mitschicken"),
            glyph: PHOTO,
            ..o()
        },
        "assistant.provider.data_collection" => FieldOverride {
            label: Some("Speichern und Training durch Anbieter"),
            help: Some(
                "Ob die Anbieter hinter OpenRouter deine Anfragen speichern oder zum \
                 Training nutzen dürfen.",
            ),
            glyph: SHIELD,
            ..o()
        },
        "assistant.provider.zdr" => FieldOverride {
            label: Some("Nur Anbieter ohne Datenspeicherung"),
            help: Some("„Zero Data Retention“. Schränkt die Auswahl der Anbieter stark ein."),
            glyph: SHIELD,
            ..o()
        },
        "speech.engine" => FieldOverride {
            label: Some("Erkennungsmodell"),
            glyph: MIC,
            ..o()
        },
        "speech.language" => FieldOverride {
            label: Some("Sprache"),
            help: Some("Sprachcode wie „de“ oder „en“. Leer = automatisch erkennen."),
            glyph: GLOBE,
            control: Some(Control::Language),
            ..o()
        },
        "speech.silence_ms" => FieldOverride {
            label: Some("Satzende nach Stille"),
            help: Some("Nach so viel Stille wird ein Satz abgeschlossen und erkannt."),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 100,
                max: 5000,
                unit: "ms",
            }),
            ..o()
        },
        "speech.send_after_ms" => FieldOverride {
            label: Some("Absenden nach Stille"),
            help: Some("Nach so viel Stille wird die Frage an die KI geschickt."),
            glyph: SEND,
            control: Some(Control::Number {
                min: 300,
                max: 10_000,
                unit: "ms",
            }),
            ..o()
        },
        "ocr.engine" => FieldOverride {
            label: Some("Verfahren"),
            help: Some(
                "PaddleOCR braucht die Modelle unter „Modelle“; die Windows-Texterkennung ist in Windows enthalten.",
            ),
            glyph: TEXT,
            ..o()
        },
        "ocr.charset" => FieldOverride {
            label: Some("Zeichenvorrat"),
            glyph: TEXT,
            ..o()
        },
        "circle.lens_handoff" => FieldOverride {
            label: Some("Übergabe an Google Lens"),
            help: Some("Wie der markierte Ausschnitt an Google Lens im Browser geht."),
            glyph: CROP,
            ..o()
        },
        "history.enabled" => FieldOverride {
            label: Some("Unterhaltungen speichern"),
            help: Some("Im Verlauf dieser App, nur auf diesem Gerät."),
            glyph: HISTORY,
            ..o()
        },
        "history.store_screenshots" => FieldOverride {
            label: Some("Bildschirmfotos mitspeichern"),
            help: Some(
                "Bildschirmfotos und Ausschnitte im Verlauf behalten (braucht Speicherplatz).",
            ),
            glyph: PHOTO,
            ..o()
        },
        "history.retention_days" => FieldOverride {
            label: Some("Aufbewahrung"),
            help: Some("Ältere Unterhaltungen werden automatisch gelöscht. 0 = nie."),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 0,
                max: 3650,
                unit: "Tage",
            }),
            ..o()
        },
        "runtime.ocr.enabled" => FieldOverride {
            label: Some("Für andere Programme freigeben"),
            glyph: TEXT,
            ..o()
        },
        "runtime.stt.enabled" => FieldOverride {
            label: Some("Für andere Programme freigeben"),
            glyph: MIC,
            ..o()
        },
        "runtime.ocr.idle_s" => FieldOverride {
            label: Some("Entladen nach"),
            help: Some("So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 150 MB)."),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: "s",
            }),
            ..o()
        },
        "runtime.stt.idle_s" => FieldOverride {
            label: Some("Entladen nach"),
            help: Some("So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 750 MB)."),
            glyph: CLOCK,
            control: Some(Control::Number {
                min: 5,
                max: 3600,
                unit: "s",
            }),
            ..o()
        },
        "ui.theme" => FieldOverride {
            label: Some("Farbschema"),
            help: Some(""),
            glyph: COLOR,
            ..o()
        },
        "general.autostart" => FieldOverride {
            label: Some("Mit Windows starten"),
            help: Some(
                "Startet den Hintergrunddienst bei der Anmeldung. Er braucht im Ruhezustand \
                 weniger als 5 MB Arbeitsspeicher.",
            ),
            glyph: POWER,
            ..o()
        },
        _ => o(),
    }
}
