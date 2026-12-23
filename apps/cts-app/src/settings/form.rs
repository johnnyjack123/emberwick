//! Editing state of the settings page, independent of the UI so it can be tested.
//!
//! Values live in a TOML table (the serialized [`Config`]) and are addressed by dotted
//! path; that keeps the form generic over the config's fields. Text the user typed
//! that is not (yet) a valid value is kept separately with its error, so the field
//! shows what was typed while the table only ever holds valid values.

use std::collections::BTreeMap;

use cts_core::config::{AiService, Config};
use cts_core::hotkey::Chord;

use super::overrides::Control;
use super::schema::{self, Field, Item};

/// What the catalog knows about a model id, for the notes under the model fields.
pub trait ModelInfo {
    /// `None` if the list is not loaded or the model is unknown.
    fn accepts_images(&self, id: &str) -> Option<bool>;
    fn is_loaded(&self) -> bool;
}

/// For tests: no model list loaded.
#[cfg(test)]
pub struct NoCatalog;

#[cfg(test)]
impl ModelInfo for NoCatalog {
    fn accepts_images(&self, _: &str) -> Option<bool> {
        None
    }
    fn is_loaded(&self) -> bool {
        false
    }
}

pub struct Form {
    pub items: Vec<Item>,
    saved: toml::Table,
    work: toml::Table,
    /// Typed text that is not a valid value: path → text.
    raw: BTreeMap<String, String>,
}

/// One row's derived state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowState {
    pub checked: bool,
    pub text: String,
    pub choice: i32,
    pub error: String,
    pub note: String,
    /// 0 neutral, 1 good, 2 warning.
    pub note_kind: i32,
}

fn to_table(config: &Config) -> toml::Table {
    match toml::Value::try_from(config) {
        Ok(toml::Value::Table(t)) => t,
        _ => toml::Table::new(),
    }
}

pub fn get<'a>(table: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
    let mut parts = path.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

fn set(table: &mut toml::Table, path: &str, value: toml::Value) {
    let mut parts: Vec<&str> = path.split('.').collect();
    let Some(last) = parts.pop() else {
        return;
    };
    let mut current = table;
    for part in parts {
        let entry = current
            .entry(part.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(inner) = entry.as_table_mut() else {
            return;
        };
        current = inner;
    }
    current.insert(last.to_string(), value);
}

impl Form {
    pub fn new(config: &Config) -> Form {
        let table = to_table(config);
        Form {
            items: schema::items(),
            saved: table.clone(),
            work: table,
            raw: BTreeMap::new(),
        }
    }

    pub fn fields(&self) -> impl Iterator<Item = &Field> {
        self.items.iter().filter_map(|i| match i {
            Item::Field(f) => Some(f),
            _ => None,
        })
    }

    pub fn field(&self, path: &str) -> Option<&Field> {
        self.fields().find(|f| f.path == path)
    }

    pub fn is_dirty(&self) -> bool {
        self.work != self.saved || !self.raw.is_empty()
    }

    pub fn value(&self, path: &str) -> Option<&toml::Value> {
        get(&self.work, path)
    }

    pub fn str_value(&self, path: &str) -> &str {
        self.value(path).and_then(|v| v.as_str()).unwrap_or("")
    }

    pub fn set_bool(&mut self, path: &str, on: bool) {
        set(&mut self.work, path, toml::Value::Boolean(on));
    }

    /// Picks option `index` of a choice field.
    pub fn set_choice(&mut self, path: &str, index: usize) {
        let Some(Control::Choice(name)) = self.field(path).map(|f| f.control.clone()) else {
            return;
        };
        if let Some((toml, _)) = schema::find_choice(name).and_then(|c| c.options.get(index)) {
            set(&mut self.work, path, toml::Value::String(toml.to_string()));
        }
    }

    /// Applies typed text. Invalid input is remembered with its error instead.
    pub fn set_text(&mut self, path: &str, text: &str) {
        let Some(control) = self.field(path).map(|f| f.control.clone()) else {
            return;
        };
        match control {
            Control::Number { min, max, .. } => match text.trim().parse::<i64>() {
                Ok(n) if (min..=max).contains(&n) => {
                    self.raw.remove(path);
                    set(&mut self.work, path, toml::Value::Integer(n));
                }
                _ => {
                    self.raw.insert(path.to_string(), text.to_string());
                }
            },
            Control::Hotkey => {
                let trimmed = text.trim();
                match Chord::parse(trimmed) {
                    _ if trimmed.is_empty() => {
                        self.raw.remove(path);
                        set(&mut self.work, path, toml::Value::String(String::new()));
                    }
                    Ok(chord) => {
                        self.raw.remove(path);
                        set(&mut self.work, path, toml::Value::String(chord.to_string()));
                    }
                    Err(_) => {
                        self.raw.insert(path.to_string(), text.to_string());
                    }
                }
            }
            _ => {
                if text_error(path, &control, text).is_some() {
                    self.raw.insert(path.to_string(), text.to_string());
                } else {
                    self.raw.remove(path);
                    set(&mut self.work, path, toml::Value::String(text.trim().to_string()));
                }
            }
        }
    }

    /// The service chosen in the working copy.
    pub fn service(&self) -> AiService {
        let chosen = self.str_value("assistant.service");
        AiService::ALL
            .iter()
            .copied()
            .find(|s| s.as_str() == chosen)
            .unwrap_or(AiService::OpenRouter)
    }

    /// Settings of the other services are hidden.
    pub fn is_shown(&self, item: &Item) -> bool {
        item.service().is_none_or(|s| s == self.service())
    }

    /// Only shown fields count: the user cannot fix what they cannot see.
    pub fn has_errors(&self, models: &dyn ModelInfo) -> bool {
        let paths: Vec<String> = self
            .items
            .iter()
            .filter(|i| self.is_shown(i))
            .filter_map(|i| match i {
                Item::Field(f) => Some(f.path.clone()),
                _ => None,
            })
            .collect();
        paths.iter().any(|p| !self.row(p, models).error.is_empty())
    }

    /// Derived state of the row for `path`.
    pub fn row(&self, path: &str, models: &dyn ModelInfo) -> RowState {
        let Some(field) = self.field(path) else {
            return RowState::default();
        };
        let value = self.value(path);
        let mut row = RowState {
            checked: value.and_then(|v| v.as_bool()).unwrap_or(false),
            ..Default::default()
        };
        match &field.control {
            Control::Choice(name) => {
                let current = value.and_then(|v| v.as_str()).unwrap_or("");
                row.choice = schema::find_choice(name)
                    .and_then(|c| c.options.iter().position(|(t, _)| *t == current))
                    .map_or(0, |i| i as i32);
            }
            Control::Number { .. } => {
                row.text = value
                    .and_then(|v| v.as_integer())
                    .map(|n| n.to_string())
                    .unwrap_or_default();
            }
            Control::Switch => {}
            _ => row.text = value.and_then(|v| v.as_str()).unwrap_or("").to_string(),
        }
        if let Some(raw) = self.raw.get(path) {
            row.text = raw.clone();
            row.error = raw_error(&field.control, path, raw);
        } else {
            row.error = self.cross_check(path).unwrap_or_default();
        }
        if row.error.is_empty() {
            (row.note, row.note_kind) = self.note(field, models);
        }
        row
    }

    /// Rules that involve more than one field.
    fn cross_check(&self, path: &str) -> Option<String> {
        match path {
            "assistant.openai.model" | "assistant.anthropic.model" => self
                .str_value(path)
                .trim()
                .is_empty()
                .then(|| "Bitte ein Modell angeben.".to_string()),
            "speech.send_after_ms" => {
                let silence = self.value("speech.silence_ms")?.as_integer()?;
                let send = self.value(path)?.as_integer()?;
                (send < silence).then(|| {
                    format!("Muss mindestens so lang sein wie „Satzende nach Stille“ ({silence} ms).")
                })
            }
            _ => None,
        }
    }

    fn note(&self, field: &Field, models: &dyn ModelInfo) -> (String, i32) {
        let Control::Model { vision } = field.control else {
            return (String::new(), 0);
        };
        let id = self.str_value(&field.path).trim().to_string();
        if !models.is_loaded() {
            return (String::new(), 0);
        }
        if vision && id.is_empty() {
            let main = self.str_value("assistant.model").trim().to_string();
            return match models.accepts_images(&main) {
                Some(true) => (format!("Leer: „{main}“ wird verwendet, es versteht Bilder."), 1),
                Some(false) => (
                    format!("„{main}“ versteht keine Bilder. Für Bildschirmfotos bitte ein Bildmodell wählen."),
                    2,
                ),
                None => (String::new(), 0),
            };
        }
        match models.accepts_images(&id) {
            Some(true) => ("Versteht Bilder.".into(), 1),
            Some(false) if vision => ("Dieses Modell versteht keine Bilder.".into(), 2),
            Some(false) => ("Versteht nur Text.".into(), 0),
            None => ("Nicht in der Modellliste von OpenRouter.".into(), 2),
        }
    }

    /// The config to save, or a German message if the table does not form one.
    pub fn config(&self) -> Result<Config, String> {
        toml::Value::Table(self.work.clone())
            .try_into::<Config>()
            .map_err(|e| format!("Die Einstellungen passen nicht zusammen: {e}"))
    }

    pub fn mark_saved(&mut self) {
        self.saved = self.work.clone();
    }

    pub fn discard(&mut self) {
        self.work = self.saved.clone();
        self.raw.clear();
    }

    /// Resets the working copy to defaults; still needs saving.
    pub fn reset_to_defaults(&mut self) {
        self.work = to_table(&Config::default());
        self.raw.clear();
    }
}

fn raw_error(control: &Control, path: &str, raw: &str) -> String {
    match control {
        Control::Number { min, max, unit } => {
            let unit = if unit.is_empty() { String::new() } else { format!(" {unit}") };
            format!("Bitte eine ganze Zahl von {min} bis {max}{unit} eingeben.")
        }
        Control::Hotkey => match Chord::parse(raw.trim()) {
            Err(e) => format!("{e}."),
            Ok(_) => String::new(),
        },
        other => text_error(path, other, raw).unwrap_or_default(),
    }
}

fn text_error(path: &str, control: &Control, text: &str) -> Option<String> {
    let t = text.trim();
    match control {
        Control::Model { vision } => {
            if t.is_empty() {
                return (!vision).then(|| "Bitte ein Modell angeben.".to_string());
            }
            let well_formed = t.contains('/')
                && !t.starts_with('/')
                && !t.ends_with('/')
                && !t.chars().any(char::is_whitespace);
            (!well_formed).then(|| "Modell-IDs haben die Form „anbieter/modell“.".to_string())
        }
        Control::Language => {
            let ok = t.is_empty() || ((2..=3).contains(&t.len()) && t.chars().all(|c| c.is_ascii_lowercase()));
            (!ok).then(|| "Bitte einen Sprachcode wie „de“ oder „en“ eingeben oder leer lassen.".to_string())
        }
        Control::Price => (!t.is_empty() && cts_core::config::parse_price(t).is_none())
            .then(|| "Bitte einen Preis wie „0,25“ eingeben oder leer lassen.".to_string()),
        Control::Text { .. } if path == "assistant.openai.base_url" => {
            let host = t
                .strip_prefix("https://")
                .or_else(|| t.strip_prefix("http://"))
                .map(|rest| rest.split('/').next().unwrap_or(""));
            match host {
                Some(h) if !h.is_empty() && !t.chars().any(char::is_whitespace) => None,
                _ => Some("Bitte eine Adresse wie „https://api.openai.com/v1“ eingeben.".to_string()),
            }
        }
        Control::Text { .. } if path == "assistant.system_prompt" => None,
        _ => None,
    }
}

/// Turns a key press reported by Slint into a chord like „Strg+Alt+K“. Empty while
/// only modifiers are held. Keys a chord cannot name are passed through so the
/// field can explain the problem.
pub fn chord_from_key(text: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> String {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return String::new();
    };
    let key: String = match c {
        '\u{10}'..='\u{18}' => return String::new(),
        '\u{8}' | '\u{1b}' | '\u{19}' => return String::new(),
        ' ' => "Leertaste".into(),
        '\t' => "Tab".into(),
        '\n' | '\r' => "Eingabe".into(),
        '\u{7f}' => "Entf".into(),
        '\u{F700}' => "Oben".into(),
        '\u{F701}' => "Unten".into(),
        '\u{F702}' => "Links".into(),
        '\u{F703}' => "Rechts".into(),
        '\u{F704}'..='\u{F71B}' => format!("F{}", c as u32 - 0xF704 + 1),
        '\u{F727}' => "Einfg".into(),
        '\u{F729}' => "Pos1".into(),
        '\u{F72B}' => "Ende".into(),
        '\u{F72C}' => "BildAuf".into(),
        '\u{F72D}' => "BildAb".into(),
        '\u{F730}' => "Pause".into(),
        '\u{F731}' => "Druck".into(),
        c if ('\u{F700}'..='\u{F8FF}').contains(&c) => return String::new(),
        c => c.to_uppercase().collect(),
    };
    let mut parts = Vec::new();
    if ctrl {
        parts.push("Strg".to_string());
    }
    if alt {
        parts.push("Alt".to_string());
    }
    if shift {
        parts.push("Umschalt".to_string());
    }
    if meta {
        parts.push("Win".to_string());
    }
    parts.push(key);
    let joined = parts.join("+");
    Chord::parse(&joined)
        .map(|c| c.to_string())
        .unwrap_or(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl ModelInfo for Fake {
        fn accepts_images(&self, id: &str) -> Option<bool> {
            match id {
                "deepseek/deepseek-v4.1-flash" | "x/vision" => Some(true),
                "x/text" => Some(false),
                _ => None,
            }
        }
        fn is_loaded(&self) -> bool {
            true
        }
    }

    #[test]
    fn edits_change_the_config_and_mark_dirty() {
        let mut form = Form::new(&Config::default());
        assert!(!form.is_dirty());
        form.set_bool("history.enabled", false);
        form.set_choice("ui.theme", 2);
        form.set_text("speech.silence_ms", "800");
        form.set_text("hotkeys.extra_hotkey", "ctrl+alt+k");
        assert!(form.is_dirty());
        let c = form.config().unwrap();
        assert!(!c.history.enabled);
        assert_eq!(c.ui.theme, cts_core::config::Theme::Dark);
        assert_eq!(c.speech.silence_ms, 800);
        assert_eq!(c.hotkeys.extra_hotkey, "Strg+Alt+K");
        form.mark_saved();
        assert!(!form.is_dirty());
    }

    #[test]
    fn invalid_input_shows_an_error_and_keeps_the_last_valid_value() {
        let mut form = Form::new(&Config::default());
        form.set_text("history.retention_days", "viele");
        let row = form.row("history.retention_days", &NoCatalog);
        assert_eq!(row.text, "viele");
        assert!(row.error.contains("0 bis 3650"), "{}", row.error);
        assert!(form.has_errors(&NoCatalog));
        assert_eq!(form.config().unwrap().history.retention_days, 90);

        form.set_text("history.retention_days", "30");
        assert!(!form.has_errors(&NoCatalog));

        form.set_text("hotkeys.extra_hotkey", "Strg+Hyper");
        assert!(form.row("hotkeys.extra_hotkey", &NoCatalog).error.contains("Hyper"));
        form.set_text("speech.language", "Deutsch");
        assert!(!form.row("speech.language", &NoCatalog).error.is_empty());
        form.set_text("assistant.model", "");
        assert_eq!(form.row("assistant.model", &NoCatalog).error, "Bitte ein Modell angeben.");
        form.set_text("assistant.vision_model", "");
        assert_eq!(form.row("assistant.vision_model", &NoCatalog).error, "");
    }

    #[test]
    fn send_delay_may_not_be_shorter_than_the_sentence_end() {
        let mut form = Form::new(&Config::default());
        form.set_text("speech.silence_ms", "1500");
        assert!(form.row("speech.send_after_ms", &NoCatalog).error.contains("1500 ms"));
        form.set_text("speech.send_after_ms", "1500");
        assert!(!form.has_errors(&NoCatalog));
    }

    #[test]
    fn model_notes_tell_whether_images_work() {
        let mut form = Form::new(&Config::default());
        assert_eq!(form.row("assistant.model", &Fake).note, "Versteht Bilder.");
        assert_eq!(form.row("assistant.vision_model", &Fake).note_kind, 1);
        form.set_text("assistant.model", "x/text");
        assert_eq!(form.row("assistant.vision_model", &Fake).note_kind, 2);
        form.set_text("assistant.vision_model", "x/unbekannt");
        assert!(form.row("assistant.vision_model", &Fake).note.contains("Nicht in der Modellliste"));
        assert_eq!(form.row("assistant.model", &NoCatalog).note, "");
    }

    #[test]
    fn only_the_chosen_service_is_shown_and_checked() {
        let mut form = Form::new(&Config::default());
        let shown = |form: &Form, path: &str| {
            form.items
                .iter()
                .any(|i| matches!(i, Item::Field(f) if f.path == path) && form.is_shown(i))
        };
        assert!(shown(&form, "assistant.model"));
        assert!(!shown(&form, "assistant.anthropic.model"));
        assert!(shown(&form, "assistant.system_prompt"));

        // A broken value of a hidden service does not block saving.
        form.set_text("assistant.openai.base_url", "localhost");
        assert!(!form.row("assistant.openai.base_url", &NoCatalog).error.is_empty());
        assert!(!form.has_errors(&NoCatalog));

        let openai = AiService::ALL.iter().position(|s| *s == AiService::OpenAi).unwrap();
        form.set_choice("assistant.service", openai);
        assert_eq!(form.service(), AiService::OpenAi);
        assert!(shown(&form, "assistant.openai.model") && !shown(&form, "assistant.model"));
        assert!(form.has_errors(&NoCatalog), "bad address and no model");
        form.set_text("assistant.openai.base_url", "http://localhost:1234/v1");
        assert_eq!(form.row("assistant.openai.model", &NoCatalog).error, "Bitte ein Modell angeben.");
        form.set_text("assistant.openai.model", "qwen3-8b");
        assert!(!form.has_errors(&NoCatalog));

        form.set_text("assistant.openai.prices.input", "0,5 €");
        assert!(form.has_errors(&NoCatalog));
        form.set_text("assistant.openai.prices.input", "0,5");
        form.set_text("assistant.openai.prices.output", "1.5");
        assert!(!form.has_errors(&NoCatalog));
        let c = form.config().unwrap();
        assert_eq!(c.assistant.service, AiService::OpenAi);
        assert_eq!(c.assistant.openai.prices.parsed(), Some((0.5, 1.5, None)));
        assert_eq!(c.assistant.model, cts_core::config::DEFAULT_MODEL, "OpenRouter's model stays");
    }

    #[test]
    fn discard_and_defaults() {
        let mut config = Config::default();
        config.history.retention_days = 7;
        let mut form = Form::new(&config);
        form.set_text("history.retention_days", "abc");
        form.discard();
        assert!(!form.is_dirty());
        form.reset_to_defaults();
        assert_eq!(form.config().unwrap(), Config::default());
        assert!(form.is_dirty());
    }

    #[test]
    fn key_presses_become_chords() {
        assert_eq!(chord_from_key("k", true, true, false, false), "Strg+Alt+K");
        assert_eq!(chord_from_key(" ", true, false, true, false), "Strg+Umschalt+Leertaste");
        // F8 alone is no valid chord; it is passed through so the field can say why.
        assert_eq!(chord_from_key("\u{F70B}", false, false, false, false), "F8");
        assert_eq!(chord_from_key("\u{F71A}", false, false, false, false), "F23");
        assert_eq!(chord_from_key("\u{11}", true, false, false, false), "", "modifier only");
        assert_eq!(chord_from_key("@", true, true, false, false), "Strg+Alt+@", "passed through for the error");
    }
}
