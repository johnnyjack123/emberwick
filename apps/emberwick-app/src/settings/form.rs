//! Editing state of the settings page, independent of the UI so it can be tested.
//!
//! Values live in a TOML table (the serialized [`Config`]) and are addressed by dotted
//! path; that keeps the form generic over the config's fields. Text the user typed
//! that is not (yet) a valid value is kept separately with its error, so the field
//! shows what was typed while the table only ever holds valid values.

use std::collections::BTreeMap;

use emberwick_core::config::{
    AiService, App, COPILOT_KEYS, Config, LocalServer, Preset, Press, Provider, SearchEngine,
    SearxngAuth, Shortcut,
};
use emberwick_core::hotkey::Chord;
use emberwick_core::shortcut::{self, Key};
use emberwick_core::i18n::{self, Lang};
use emberwick_core::tr;

use super::overrides::Control;
use super::schema::{self, Field, Item, KeyCard, PROVIDER};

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

/// The installed voices, for the voice fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Voices {
    pub list: Vec<emberwick_tts::Voice>,
    /// The voice that speaks a language when none is chosen (Q1: the first own voice of
    /// the language, else Windows' default).
    pub default_de: Option<emberwick_tts::Voice>,
    pub default_en: Option<emberwick_tts::Voice>,
}

impl Voices {
    /// The local voices (Pocket TTS, listed from their packages) and Windows' voices, as
    /// this program sees them; empty if Windows fails.
    pub fn installed() -> Voices {
        let default = |lang| emberwick_tts::default_voice(lang).ok().flatten();
        Voices {
            list: emberwick_tts::voices().unwrap_or_default(),
            default_de: default(Lang::De),
            default_en: default(Lang::En),
        }
    }

    /// The answer of the runtime's `tts.voices`: the voices every program can choose
    /// and the automatic choice per language. `None` if it doesn't read as one.
    pub fn from_runtime(answer: &serde_json::Value) -> Option<Voices> {
        let list: Vec<emberwick_tts::Voice> = answer["voices"]
            .as_array()?
            .iter()
            .filter_map(|v| {
                // Engines this build doesn't know can't be previewed or named.
                let engine = match v["engine"].as_str()? {
                    e if e == emberwick_tts::pocket::ENGINE => emberwick_tts::pocket::ENGINE,
                    e if e == emberwick_tts::onecore::ENGINE => emberwick_tts::onecore::ENGINE,
                    _ => return None,
                };
                Some(emberwick_tts::Voice {
                    id: v["id"].as_str()?.to_string(),
                    engine,
                    language: v["language"].as_str()?.to_string(),
                    name: v["name"].as_str()?.to_string(),
                    gender: match v["gender"].as_str() {
                        Some("female") => emberwick_tts::Gender::Female,
                        Some("male") => emberwick_tts::Gender::Male,
                        _ => emberwick_tts::Gender::Unknown,
                    },
                })
            })
            .collect();
        let default = |lang: Lang| {
            let id = answer["defaults"][lang.code()].as_str()?;
            list.iter().find(|v| v.id == id).cloned()
        };
        Some(Voices {
            default_de: default(Lang::De),
            default_en: default(Lang::En),
            list,
        })
    }

    /// `(id, label)` of each option of a voice field: the automatic choice first (empty
    /// id), then the own voices, then Windows' own.
    pub fn options(&self, lang: Lang) -> Vec<(String, String)> {
        let default = match lang {
            Lang::De => &self.default_de,
            Lang::En => &self.default_en,
        };
        let first = match default {
            Some(v) if v.engine == emberwick_tts::pocket::ENGINE => {
                tr!("Automatisch ({name})", "Automatic ({name})", name = v.name)
            }
            Some(v) => tr!("Automatisch (Windows: {name})", "Automatic (Windows: {name})", name = v.name),
            None => tr!("Keine Stimme installiert", "No voice installed").to_string(),
        };
        let mut voices: Vec<&emberwick_tts::Voice> = self
            .list
            .iter()
            .filter(|v| v.lang() == Some(lang))
            .collect();
        // The local voices first, then Windows' own, each by name.
        voices.sort_by(|a, b| {
            (a.engine != emberwick_tts::pocket::ENGINE, &a.name, &a.language).cmp(&(
                b.engine != emberwick_tts::pocket::ENGINE,
                &b.name,
                &b.language,
            ))
        });
        // Next to the local voices, Windows' own say where they come from.
        let mixed = voices.iter().any(|v| v.engine == emberwick_tts::pocket::ENGINE);
        std::iter::once((String::new(), first))
            .chain(voices.into_iter().map(|v| {
                let mut label = if v.language.eq_ignore_ascii_case(lang.locale()) {
                    v.name.clone()
                } else {
                    format!("{} ({})", v.name, v.language)
                };
                if mixed && v.engine == emberwick_tts::onecore::ENGINE {
                    label = tr!("{name} · Windows", "{name} · Windows", name = label);
                }
                (v.id.clone(), label)
            }))
            .collect()
    }
}

pub struct Form {
    pub items: Vec<Item>,
    pub voices: Voices,
    saved: toml::Table,
    work: toml::Table,
    /// Typed text that is not a valid value: path → text.
    raw: BTreeMap<String, String>,
    /// The provider whose fields are shown below the list.
    editing: usize,
}

/// What "Add provider" offers: a kind with its defaults, or a known local server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewProvider {
    Kind(AiService),
    Preset(Preset),
}

impl NewProvider {
    pub const ALL: [NewProvider; 6] = [
        NewProvider::Kind(AiService::OpenRouter),
        NewProvider::Kind(AiService::Anthropic),
        NewProvider::Kind(AiService::OpenAi),
        NewProvider::Preset(Preset::FoundryLocal),
        NewProvider::Preset(Preset::LmStudio),
        NewProvider::Preset(Preset::Ollama),
    ];

    pub fn label(self) -> String {
        match self {
            NewProvider::Kind(AiService::OpenAi) => {
                tr!("OpenAI-kompatibler Dienst", "OpenAI-compatible service").to_string()
            }
            NewProvider::Kind(kind) => kind.label().to_string(),
            NewProvider::Preset(p) => tr!("{name} (lokal)", "{name} (local)", name = p.name()),
        }
    }
}

/// `assistant.providers.3.model` → `assistant.providers.#.model`.
pub fn template(path: &str) -> String {
    let prefix = "assistant.providers.";
    match path.strip_prefix(prefix).and_then(|rest| rest.split_once('.')) {
        Some((index, field)) if index.parse::<usize>().is_ok() => format!("{PROVIDER}.{field}"),
        _ => path.to_string(),
    }
}

/// The entry index in a provider path.
fn provider_index(path: &str) -> Option<usize> {
    path.strip_prefix("assistant.providers.")?
        .split('.')
        .next()?
        .parse()
        .ok()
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

/// One entry of an app's shortcut list as its row shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ShortcutRow {
    /// Index in the list; a list without entries shows one empty row with index 0.
    pub index: usize,
    /// The keys in the UI language, or what was typed if it is no valid combination.
    pub text: String,
    pub press: Press,
    pub copilot: bool,
    pub error: String,
    pub note: String,
}

impl ShortcutRow {
    fn new(index: usize, entry: &Shortcut) -> Self {
        ShortcutRow {
            index,
            text: shortcut::display(entry),
            press: entry.press,
            copilot: entry.is_copilot(),
            error: String::new(),
            note: String::new(),
        }
    }
}

/// `assistant.shortcuts.2` (also with `.keys` or `.press`) → the app and the index.
pub fn shortcut_ref(path: &str) -> Option<(App, usize)> {
    App::ALL.into_iter().find_map(|app| {
        let rest = path.strip_prefix(app.section())?.strip_prefix(".shortcuts.")?;
        let index = rest.split('.').next()?.parse().ok()?;
        Some((app, index))
    })
}

fn shortcuts_path(app: App) -> String {
    format!("{}.shortcuts", app.section())
}

/// Where an app's switch and shortcuts are, for messages that name another page.
fn head_page(app: App) -> String {
    match app {
        App::Assistant => format!("{} › {}", app.name().get(), tr!("Antworten", "Answers")),
        other => other.name().get().to_string(),
    }
}

fn to_table(config: &Config) -> toml::Table {
    match toml::Value::try_from(config) {
        Ok(toml::Value::Table(t)) => t,
        _ => toml::Table::new(),
    }
}

/// A value by dotted path; a number selects an entry of a list.
pub fn get<'a>(table: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
    let mut parts = path.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = match value {
            toml::Value::Array(list) => list.get(part.parse::<usize>().ok()?)?,
            other => other.as_table()?.get(part)?,
        };
    }
    Some(value)
}

/// Sets a value by dotted path, creating tables on the way; list entries must exist.
fn set(table: &mut toml::Table, path: &str, value: toml::Value) {
    let mut parts = path.split('.').peekable();
    let Some(first) = parts.next() else {
        return;
    };
    if parts.peek().is_none() {
        table.insert(first.to_string(), value);
        return;
    }
    let mut current = table
        .entry(first.to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        current = match current {
            toml::Value::Array(list) => {
                let Some(slot) = part.parse::<usize>().ok().and_then(|i| list.get_mut(i)) else {
                    return;
                };
                if last {
                    *slot = value;
                    return;
                }
                slot
            }
            toml::Value::Table(t) => {
                if last {
                    t.insert(part.to_string(), value);
                    return;
                }
                t.entry(part.to_string())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            }
            _ => return,
        };
    }
}

fn providers_of(table: &toml::Table) -> Vec<Provider> {
    get(table, "assistant.providers")
        .and_then(toml::Value::as_array)
        .map(|list| {
            list.iter()
                .map(|v| v.clone().try_into::<Provider>().unwrap_or_default())
                .collect()
        })
        .unwrap_or_default()
}

impl Form {
    pub fn new(config: &Config) -> Form {
        let mut table = to_table(config);
        localize_prompt(&mut table, i18n::lang());
        let mut form = Form {
            items: schema::items(),
            voices: Voices::default(),
            saved: table.clone(),
            work: table,
            raw: BTreeMap::new(),
            editing: 0,
        };
        form.editing = form.active_index().unwrap_or(0);
        form
    }

    /// The providers in the working copy.
    pub fn providers(&self) -> Vec<Provider> {
        providers_of(&self.work)
    }

    /// Index of the provider that answers.
    pub fn active_index(&self) -> Option<usize> {
        let list = self.providers();
        let active = self.str_value("assistant.active");
        list.iter()
            .position(|p| p.id == active)
            .or((!list.is_empty()).then_some(0))
    }

    /// Index of the provider whose fields are shown.
    pub fn editing(&self) -> Option<usize> {
        (self.editing < self.providers().len()).then_some(self.editing)
    }

    pub fn editing_provider(&self) -> Option<Provider> {
        self.editing().and_then(|i| self.providers().into_iter().nth(i))
    }

    pub fn edit(&mut self, index: usize) {
        if index < self.providers().len() {
            self.editing = index;
        }
    }

    /// Makes provider `index` the one that answers, and shows its fields.
    pub fn activate(&mut self, index: usize) {
        if let Some(p) = self.providers().get(index) {
            set(&mut self.work, "assistant.active", toml::Value::String(p.id.clone()));
            self.editing = index;
        }
    }

    /// Appends a provider and shows its fields; the first one also answers.
    pub fn add_provider(&mut self, new: NewProvider) {
        let list = self.providers();
        let kind = match new {
            NewProvider::Kind(kind) => kind,
            NewProvider::Preset(_) => AiService::OpenAi,
        };
        let id = emberwick_core::config::new_provider_id(kind, list.iter().map(|p| p.id.as_str()));
        let provider = match new {
            NewProvider::Kind(kind) => Provider::new(kind, &id),
            NewProvider::Preset(preset) => Provider::from_preset(preset, &id),
        };
        let Ok(value) = toml::Value::try_from(&provider) else {
            return;
        };
        let assistant = self
            .work
            .entry("assistant".to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(assistant) = assistant.as_table_mut() else {
            return;
        };
        let entries = assistant
            .entry("providers".to_string())
            .or_insert_with(|| toml::Value::Array(Vec::new()));
        let Some(entries) = entries.as_array_mut() else {
            return;
        };
        entries.push(value);
        let index = entries.len() - 1;
        if list.is_empty() {
            self.activate(index);
        }
        self.editing = index;
    }

    /// Removes provider `index`; if it answered, the first one left does.
    pub fn remove_provider(&mut self, index: usize) {
        let was_active = self.active_index() == Some(index);
        let Some(entries) = self
            .work
            .get_mut("assistant")
            .and_then(toml::Value::as_table_mut)
            .and_then(|a| a.get_mut("providers"))
            .and_then(toml::Value::as_array_mut)
        else {
            return;
        };
        if index >= entries.len() {
            return;
        }
        let gone = entries.remove(index);
        // Without it, nobody would answer offline.
        let gone_id = gone.get("id").and_then(toml::Value::as_str).unwrap_or("").to_string();
        if !gone_id.is_empty() && self.str_value("assistant.offline_provider") == gone_id {
            set(&mut self.work, "assistant.offline_provider", toml::Value::String(String::new()));
        }
        // Typed text belongs to an index that may now be another provider's.
        self.raw.retain(|path, _| !path.starts_with("assistant.providers."));
        if was_active {
            let next = self.providers().first().map(|p| p.id.clone()).unwrap_or_default();
            set(&mut self.work, "assistant.active", toml::Value::String(next));
        }
        self.editing = self.active_index().unwrap_or(0);
    }

    /// Ids of saved providers the working copy no longer has: their keys go
    /// with them when the change is saved.
    pub fn removed_providers(&self) -> Vec<String> {
        let kept = self.providers();
        providers_of(&self.saved)
            .into_iter()
            .filter(|p| !kept.iter().any(|k| k.id == p.id))
            .map(|p| p.id)
            .collect()
    }

    /// The path of a field in the entry being edited.
    pub fn concrete(&self, path: &str) -> String {
        match path.strip_prefix(PROVIDER) {
            Some(rest) => format!("assistant.providers.{}{rest}", self.editing),
            None => path.to_string(),
        }
    }

    /// Labels, help and the built-in system prompt in the current language, after
    /// it changed. Unsaved edits stay.
    pub fn relabel(&mut self) {
        self.items = schema::items();
        for table in [&mut self.saved, &mut self.work] {
            localize_prompt(table, i18n::lang());
        }
    }

    pub fn fields(&self) -> impl Iterator<Item = &Field> {
        self.items.iter().filter_map(|i| match i {
            Item::Field(f) => Some(f),
            _ => None,
        })
    }

    /// The field of `path`; a provider's fields fit its kind.
    pub fn field(&self, path: &str) -> Option<Field> {
        let template = template(path);
        let mut field = self.fields().find(|f| f.path == template)?.clone();
        if let Some(p) = provider_index(path).and_then(|i| self.providers().into_iter().nth(i)) {
            super::overrides::adapt(&template, p.kind, p.local_server(), &mut field.help, &mut field.control);
        }
        Some(field)
    }

    /// Takes a value another page saved (the wake word page) into both the saved
    /// and the edited state, so the next save keeps it and it shows as no change.
    pub fn adopt(&mut self, config: &Config, path: &str) {
        if let Some(v) = get(&to_table(config), path).cloned() {
            set(&mut self.saved, path, v.clone());
            set(&mut self.work, path, v);
        }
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
        if let Some((app, i)) = shortcut_ref(path) {
            self.set_shortcut_press(app, i, index);
            return;
        }
        match self.field(path).map(|f| f.control.clone()) {
            Some(Control::Choice(name)) => {
                if let Some(toml) = schema::find_choice(name).and_then(|c| c.values.get(index)) {
                    set(&mut self.work, path, toml::Value::String(toml.to_string()));
                }
            }
            Some(Control::Voice(lang)) => {
                if let Some((id, _)) = self.voices.options(lang).into_iter().nth(index) {
                    set(&mut self.work, path, toml::Value::String(id));
                }
            }
            Some(Control::LocalProvider) => {
                if let Some((id, _)) = self.local_options().into_iter().nth(index) {
                    set(&mut self.work, path, toml::Value::String(id));
                }
            }
            _ => {}
        }
    }

    /// What "Ohne Internet" offers: no switch, then the providers of the list that run on
    /// this computer.
    pub fn local_options(&self) -> Vec<(String, String)> {
        let mut out = vec![(String::new(), tr!("Nicht wechseln", "Don't switch").to_string())];
        out.extend(
            self.providers()
                .into_iter()
                .filter(emberwick_assist::backend::runs_here)
                .map(|p| (p.id.clone(), p.display_name().to_string())),
        );
        out
    }

    /// Applies typed text. Invalid input is remembered with its error instead.
    pub fn set_text(&mut self, path: &str, text: &str) {
        if let Some((app, i)) = shortcut_ref(path) {
            self.set_shortcut_keys(app, i, text);
            return;
        }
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
            _ => {
                if text_error(&template(path), &control, text).is_some() {
                    self.raw.insert(path.to_string(), text.to_string());
                } else {
                    self.raw.remove(path);
                    set(
                        &mut self.work,
                        path,
                        toml::Value::String(text.trim().to_string()),
                    );
                }
            }
        }
    }

    /// The shortcuts of `app` in the working copy.
    pub fn shortcuts(&self, app: App) -> Vec<Shortcut> {
        get(&self.work, &shortcuts_path(app))
            .and_then(toml::Value::as_array)
            .map(|list| {
                list.iter()
                    .map(|v| v.clone().try_into::<Shortcut>().unwrap_or_default())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn put_shortcuts(&mut self, app: App, list: &[Shortcut]) {
        if let Ok(value) = toml::Value::try_from(list) {
            set(&mut self.work, &shortcuts_path(app), value);
        }
    }

    /// Text typed for entries of `app` that is no valid combination; indices move when an
    /// entry goes, so it is dropped then.
    fn forget_raw_shortcuts(&mut self, app: App) {
        let prefix = format!("{}.", shortcuts_path(app));
        self.raw.retain(|k, _| !k.starts_with(&prefix));
    }

    /// Recorded keys for entry `index` (one past the end adds an entry): `copilot`, a
    /// combination in either language, or nothing to remove the entry.
    pub fn set_shortcut_keys(&mut self, app: App, index: usize, text: &str) {
        let mut list = self.shortcuts(app);
        let text = text.trim();
        if text.is_empty() {
            if index < list.len() {
                list.remove(index);
            }
            self.forget_raw_shortcuts(app);
            self.put_shortcuts(app, &list);
            return;
        }
        let raw_key = format!("{}.{index}", shortcuts_path(app));
        let keys = if text.eq_ignore_ascii_case(COPILOT_KEYS) {
            COPILOT_KEYS.to_string()
        } else {
            match Chord::parse(text) {
                Ok(chord) => chord.canonical(),
                Err(_) => {
                    self.raw.insert(raw_key, text.to_string());
                    return;
                }
            }
        };
        self.raw.remove(&raw_key);
        match list.get_mut(index) {
            Some(entry) => entry.keys = keys,
            None => list.push(Shortcut::new(&keys, Press::Tap)),
        }
        self.put_shortcuts(app, &list);
    }

    /// Option `press` of [`Press::ALL`] for entry `index`.
    pub fn set_shortcut_press(&mut self, app: App, index: usize, press: usize) {
        let mut list = self.shortcuts(app);
        if let (Some(entry), Some(press)) = (list.get_mut(index), Press::ALL.get(press)) {
            entry.press = *press;
            self.put_shortcuts(app, &list);
        }
    }

    /// "Weiteres Tastenkürzel": an empty entry to record into; empty ones are not saved.
    pub fn add_shortcut(&mut self, app: App) {
        let mut list = self.shortcuts(app);
        if list.last().is_some_and(|s| s.keys.trim().is_empty()) {
            return;
        }
        list.push(Shortcut::default());
        self.put_shortcuts(app, &list);
    }

    /// Entries with the same keys and press: (app, index) → the message for its row.
    fn shortcut_clashes(&self) -> Vec<((App, usize), String)> {
        let entries: Vec<(App, usize, Key, Press)> = App::ALL
            .into_iter()
            .flat_map(|app| {
                self.shortcuts(app)
                    .into_iter()
                    .enumerate()
                    .filter_map(move |(i, s)| Key::of(&s).map(|k| (app, i, k, s.press)))
            })
            .collect();
        let mut out = Vec::new();
        for (a_app, a_i, key, press) in &entries {
            for (b_app, b_i, other_key, other_press) in &entries {
                if (a_app, a_i) == (b_app, b_i) || key != other_key || press != other_press {
                    continue;
                }
                let message = if a_app == b_app {
                    tr!("Doppelt eingetragen.", "Entered twice.").to_string()
                } else {
                    let other = match press {
                        Press::Tap => Press::Hold,
                        Press::Hold => Press::Tap,
                    };
                    tr!(
                        "Schon für „{app}“ vergeben. Eine andere Taste oder „{other}“ wählen.",
                        "Already used for \"{app}\". Choose another key or \"{other}\".",
                        app = b_app.name().get(),
                        other = other.label()
                    )
                };
                out.push(((*a_app, *a_i), message));
                break;
            }
        }
        out
    }

    /// For the save bar, which may be on another page than the clash: what clashes where.
    pub fn shortcut_summary(&self) -> Option<String> {
        let ((app, index), _) = self.shortcut_clashes().into_iter().next()?;
        let entry = self.shortcuts(app).get(index)?.clone();
        let key = Key::of(&entry)?;
        let mut pages: Vec<String> = Vec::new();
        for other in App::ALL {
            let hits = self
                .shortcuts(other)
                .iter()
                .filter(|s| Key::of(s) == Some(key) && s.press == entry.press)
                .count();
            for _ in 0..hits {
                pages.push(head_page(other));
            }
        }
        Some(tr!(
            "„{keys}“ ({press}) ist doppelt vergeben: {pages}.",
            "\"{keys}\" ({press}) is used twice: {pages}.",
            keys = key.display(),
            press = entry.press.label(),
            pages = pages.join(tr!(" und ", " and "))
        ))
    }

    /// The rows of an app's shortcut list; notes say what the background process cannot
    /// know from the row alone (the other app on the key, the Windows setting for the
    /// Copilot key). Whether another program holds a combination is added by the caller.
    pub fn shortcut_rows(&self, app: App) -> Vec<ShortcutRow> {
        let list = self.shortcuts(app);
        let clashes = self.shortcut_clashes();
        let config = self.config().ok();
        let count = list.len().max(1);
        (0..count)
            .map(|index| {
                let entry = list.get(index).cloned().unwrap_or_default();
                let raw = self.raw.get(&format!("{}.{index}", shortcuts_path(app)));
                let mut row = ShortcutRow::new(index, &entry);
                if let Some(raw) = raw {
                    row.text = raw.clone();
                    row.error = match Chord::parse(raw.trim()) {
                        Err(e) => format!("{e}."),
                        Ok(_) => String::new(),
                    };
                    return row;
                }
                if let Some((_, message)) = clashes.iter().find(|(at, _)| *at == (app, index)) {
                    row.error = message.clone();
                    return row;
                }
                let mut notes: Vec<String> = Vec::new();
                if let Some(c) = &config
                    && c.enabled(app)
                    && let Some(other) = shortcut::partner(c, app, &entry)
                {
                    let other = other.name().get();
                    notes.push(match (app, entry.press) {
                        (App::Assistant, Press::Tap) => tr!(
                            "Gedrückt halten öffnet „{other}“; Zuhören, solange du hältst, gibt es so nicht.",
                            "Holding opens \"{other}\"; listening while you hold isn't available this way.",
                            other = other
                        ),
                        (_, Press::Tap) => tr!(
                            "Gedrückt halten öffnet „{other}“.",
                            "Holding opens \"{other}\".",
                            other = other
                        ),
                        (_, Press::Hold) => tr!(
                            "Kurz drücken öffnet „{other}“.",
                            "Tapping opens \"{other}\".",
                            other = other
                        ),
                    });
                }
                if entry.is_copilot() {
                    notes.push(tr!(
                        "Dafür muss {app} in den Windows-Einstellungen als App für die Copilot-Taste gewählt sein (Bluetooth und Geräte › Tastatur). Geht das nicht, hilft „Copilot-Taste direkt abfangen“ unter Allgemein.",
                        "For this, {app} must be chosen as the app for the Copilot key in the Windows settings (Bluetooth & devices › Keyboard). If that isn't possible, turn on \"Catch the Copilot key directly\" under General.",
                        app = emberwick_core::app::DISPLAY_NAME
                    ));
                }
                row.note = notes.join(" ");
                row
            })
            .collect()
    }

    /// Settings that do not apply are hidden: those of another kind of provider,
    /// and those of a search engine that is not chosen.
    pub fn is_shown(&self, item: &Item) -> bool {
        let key = match item {
            Item::Section { .. } | Item::Providers | Item::Shortcuts(_) | Item::WakeLine => return true,
            Item::WebTest => {
                return self.value("assistant.web.enabled").and_then(toml::Value::as_bool) == Some(true);
            }
            Item::LocalModel => {
                return self
                    .editing_provider()
                    .is_some_and(|p| p.local_server() == LocalServer::Foundry);
            }
            Item::ApiKey(card) => {
                let engine = self.str_value("assistant.web.engine");
                let web = self.value("assistant.web.enabled").and_then(toml::Value::as_bool) == Some(true);
                return match card {
                    // Started by the app on this device: nothing to sign in to.
                    KeyCard::Provider => self
                        .editing_provider()
                        .is_some_and(|p| p.local_server() == LocalServer::None),
                    KeyCard::Brave => web && engine == SearchEngine::Brave.as_str(),
                    KeyCard::Tavily => web && engine == SearchEngine::Tavily.as_str(),
                    KeyCard::Searxng => {
                        web && engine == SearchEngine::Searxng.as_str()
                            && self.str_value("assistant.web.searxng_auth") != SearxngAuth::None.as_str()
                    }
                };
            }
            Item::SubSection { key, .. } => key.as_str(),
            Item::Field(f) => f.path.as_str(),
        };
        if let Some(rest) = key.strip_prefix(PROVIDER) {
            let Some(p) = self.editing_provider() else {
                return false;
            };
            let field = rest.trim_start_matches('.');
            return match field.split('.').next().unwrap_or("") {
                "base_url" | "local_server" => p.kind == AiService::OpenAi,
                "prices" => p.user_prices().is_some(),
                _ => true,
            };
        }
        if key == "assistant.provider" || key.starts_with("assistant.provider.") {
            return self.editing_provider().is_some_and(|p| p.kind == AiService::OpenRouter);
        }
        if let Some(field) = key.strip_prefix("assistant.web.") {
            let on = |path: &str, value: &str| self.str_value(path) == value;
            let web = self.value("assistant.web.enabled").and_then(toml::Value::as_bool) == Some(true);
            let searxng = on("assistant.web.engine", SearchEngine::Searxng.as_str());
            return match field {
                "enabled" => true,
                "engine" => web,
                "searxng_url" | "searxng_auth" => web && searxng,
                "searxng_user" => web && searxng && on("assistant.web.searxng_auth", SearxngAuth::Basic.as_str()),
                "searxng_header" => web && searxng && on("assistant.web.searxng_auth", SearxngAuth::Header.as_str()),
                _ => web,
            };
        }
        true
    }

    /// Only shown fields count: the user cannot fix what they cannot see.
    pub fn has_errors(&self, models: &dyn ModelInfo) -> bool {
        let paths: Vec<String> = self
            .items
            .iter()
            .filter(|i| self.is_shown(i))
            .filter_map(|i| match i {
                Item::Field(f) => Some(self.concrete(&f.path)),
                _ => None,
            })
            .collect();
        paths.iter().any(|p| !self.row(p, models).error.is_empty())
            || App::ALL
                .into_iter()
                .any(|app| self.shortcut_rows(app).iter().any(|r| !r.error.is_empty()))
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
                    .and_then(|c| c.values.iter().position(|t| *t == current))
                    .map_or(0, |i| i as i32);
            }
            Control::Number { .. } => {
                row.text = value
                    .and_then(|v| v.as_integer())
                    .map(|n| n.to_string())
                    .unwrap_or_default();
            }
            Control::Voice(lang) => {
                let current = value.and_then(|v| v.as_str()).unwrap_or("").trim();
                let options = self.voices.options(*lang);
                match options
                    .iter()
                    .position(|(id, _)| id.eq_ignore_ascii_case(current))
                {
                    Some(i) => row.choice = i as i32,
                    None => {
                        row.note = tr!(
                            "„{id}“ ist nicht installiert; es spricht die Standardstimme.",
                            "\"{id}\" isn't installed; the default voice speaks.",
                            id = current
                        );
                        row.note_kind = 2;
                    }
                }
                if options.len() == 1 {
                    row.note = tr!(
                        "Stimmen kommen mit dem Sprachpaket in den Windows-Einstellungen (Zeit und Sprache › Sprache). Eigene Stimmen lädst du in {runtime}, über die Zeile „Sprachausgabe“ oben.",
                        "Voices come with the language pack in the Windows settings (Time & language › Language). You get own voices in {runtime}, through the Speech output line above.",
                        runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
                    );
                    row.note_kind = 2;
                }
                return row;
            }
            Control::LocalProvider => {
                let current = value.and_then(|v| v.as_str()).unwrap_or("").trim();
                let options = self.local_options();
                row.choice = options.iter().position(|(id, _)| id == current).map_or(0, |i| i as i32);
                (row.note, row.note_kind) = self.offline_note(current, options.len() > 1);
                return row;
            }
            Control::Switch => {}
            _ => row.text = value.and_then(|v| v.as_str()).unwrap_or("").to_string(),
        }
        if let Some(raw) = self.raw.get(path) {
            row.text = raw.clone();
            row.error = raw_error(&field.control, &template(path), raw);
        } else {
            row.error = self.cross_check(path).unwrap_or_default();
        }
        if row.error.is_empty() {
            (row.note, row.note_kind) = self.note(path, &field, models);
        }
        row
    }

    /// Rules that involve more than one field.
    fn cross_check(&self, path: &str) -> Option<String> {
        match template(path).as_str() {
            "assistant.providers.#.model" => self
                .str_value(path)
                .trim()
                .is_empty()
                .then(|| tr!("Bitte ein Modell angeben.", "Please enter a model.").to_string()),
            "assistant.web.searxng_url" => {
                let url = self.str_value(path).trim();
                let engine = self.str_value("assistant.web.engine");
                (url.is_empty() && engine == SearchEngine::Searxng.as_str()).then(|| {
                    tr!(
                        "Ohne Adresse sucht der Assistent in der Wikipedia.",
                        "Without an address, the assistant searches Wikipedia."
                    )
                    .to_string()
                })
            }
            "speech.send_after_ms" => {
                let silence = self.value("speech.silence_ms")?.as_integer()?;
                let send = self.value(path)?.as_integer()?;
                (send < silence).then(|| {
                    tr!(
                        "Muss mindestens so lang sein wie „{label}“ ({silence} ms).",
                        "Must be at least as long as \"{label}\" ({silence} ms).",
                        label = super::overrides::SENTENCE_END.get(),
                        silence = silence
                    )
                })
            }
            _ => None,
        }
    }

    fn note(&self, path: &str, field: &Field, models: &dyn ModelInfo) -> (String, i32) {
        if template(path) == "assistant.providers.#.base_url" {
            return self.local_note(path);
        }
        let Control::Model { vision } = field.control else {
            return (String::new(), 0);
        };
        let id = self.str_value(path).trim().to_string();
        if !models.is_loaded() {
            return (String::new(), 0);
        }
        if vision && id.is_empty() {
            let sibling = path.replace(".vision_model", ".model");
            let main = self.str_value(&sibling).trim().to_string();
            return match models.accepts_images(&main) {
                Some(true) => (
                    tr!(
                        "Leer: „{main}“ wird verwendet, es versteht Bilder.",
                        "Empty: \"{main}\" is used, it understands images.",
                        main = main
                    ),
                    1,
                ),
                Some(false) => (
                    tr!(
                        "„{main}“ versteht keine Bilder. Für Bildschirmfotos bitte ein Bildmodell wählen.",
                        "\"{main}\" doesn't understand images. Please choose an image model for screenshots.",
                        main = main
                    ),
                    2,
                ),
                None => (String::new(), 0),
            };
        }
        match models.accepts_images(&id) {
            Some(true) => (tr!("Versteht Bilder.", "Understands images.").into(), 1),
            Some(false) if vision => (
                tr!(
                    "Dieses Modell versteht keine Bilder.",
                    "This model doesn't understand images."
                )
                .into(),
                2,
            ),
            Some(false) => (
                tr!("Versteht nur Text.", "Understands text only.").into(),
                0,
            ),
            None => (
                tr!(
                    "Nicht in der Modellliste von OpenRouter.",
                    "Not in OpenRouter's model list."
                )
                .into(),
                2,
            ),
        }
    }

    /// Under "Ohne Internet": how to get a choice, or why the chosen one would not answer.
    fn offline_note(&self, current: &str, any_local: bool) -> (String, i32) {
        if !any_local {
            return (
                tr!(
                    "Dafür oben einen Anbieter hinzufügen, der auf diesem Gerät läuft: Foundry Local, LM Studio oder Ollama.",
                    "For this, add a provider above that runs on this device: Foundry Local, LM Studio or Ollama."
                )
                .to_string(),
                0,
            );
        }
        let chosen = self.providers().into_iter().find(|p| p.id == current);
        let llm_on = self.value("runtime.llm.enabled").and_then(toml::Value::as_bool) != Some(false);
        match chosen {
            Some(p) if p.local_server() == LocalServer::Foundry && !llm_on => (
                tr!(
                    "Das Sprachmodell ist in {runtime} ausgeschaltet; ohne Internet antwortet so niemand.",
                    "The language model is off in {runtime}; without internet, nobody answers then.",
                    runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
                ),
                2,
            ),
            None if !current.is_empty() => (
                tr!(
                    "Der gewählte Anbieter ist nicht mehr in der Liste; es wird nicht gewechselt.",
                    "The chosen provider is no longer in the list; there is no switch."
                )
                .to_string(),
                2,
            ),
            _ => (String::new(), 0),
        }
    }

    /// Foundry Local listens only where its config says; the app starts it there.
    fn local_note(&self, path: &str) -> (String, i32) {
        let Some(p) = provider_index(path).and_then(|i| self.providers().into_iter().nth(i)) else {
            return (String::new(), 0);
        };
        if p.local_server() != LocalServer::Foundry {
            return (String::new(), 0);
        }
        match emberwick_models::foundry::loopback_port(&p.base_url) {
            // {Runtime} sets this port when it installs the model (7.5).
            Some(port) if port == emberwick_core::config::FOUNDRY_PORT => (
                tr!(
                    "Foundry Local muss auf Port {port} eingestellt sein; das erledigt {runtime}, wenn es das Modell lädt.",
                    "Foundry Local must be set to port {port}; {runtime} does that when it gets the model.",
                    port = port,
                    runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
                ),
                0,
            ),
            Some(port) => (
                tr!(
                    "{runtime} stellt Foundry Local auf Port {default} ein. Für Port {port} stellst du Foundry Local selbst um: foundry config set port {port}",
                    "{runtime} sets Foundry Local to port {default}. For port {port}, change Foundry Local yourself: foundry config set port {port}",
                    runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME,
                    default = emberwick_core::config::FOUNDRY_PORT,
                    port = port
                ),
                2,
            ),
            None => (
                tr!(
                    "Foundry Local startet die App nur unter einer lokalen Adresse mit Port, z. B. http://127.0.0.1:5273/v1.",
                    "The app starts Foundry Local only at a local address with a port, for example http://127.0.0.1:5273/v1."
                )
                .to_string(),
                2,
            ),
        }
    }

    /// The config to save, or a message for the user if the table does not form one.
    /// Shortcut entries nothing was recorded into are left out.
    pub fn config(&self) -> Result<Config, String> {
        let mut config = toml::Value::Table(self.work.clone())
            .try_into::<Config>()
            .map_err(|e| {
                tr!(
                    "Die Einstellungen passen nicht zusammen: {e}",
                    "The settings don't fit together: {e}",
                    e = e
                )
            })?;
        for app in App::ALL {
            config.shortcuts_mut(app).retain(|s| !s.keys.trim().is_empty());
        }
        Ok(config)
    }

    pub fn mark_saved(&mut self) {
        self.saved = self.work.clone();
    }

    pub fn discard(&mut self) {
        self.work = self.saved.clone();
        self.raw.clear();
        self.editing = self.active_index().unwrap_or(0);
    }

    /// Resets the working copy to defaults; still needs saving.
    pub fn reset_to_defaults(&mut self) {
        self.work = to_table(&Config::default());
        self.raw.clear();
        self.editing = self.active_index().unwrap_or(0);
    }
}

/// Shows the built-in prompt in `lang`; it is the one that is sent (see
/// `Assistant::effective_system_prompt`). A prompt of the user's own stays.
fn localize_prompt(table: &mut toml::Table, lang: Lang) {
    let Some(assistant) = table
        .get_mut("assistant")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    let Some(prompt) = assistant.get("system_prompt").and_then(toml::Value::as_str) else {
        return;
    };
    let mut a = emberwick_core::config::Assistant {
        system_prompt: prompt.to_string(),
        ..Default::default()
    };
    a.localize_system_prompt(lang);
    assistant.insert("system_prompt".into(), toml::Value::String(a.system_prompt));
}

fn raw_error(control: &Control, path: &str, raw: &str) -> String {
    match control {
        Control::Number { min, max, unit } => {
            let unit = if unit.get().is_empty() {
                String::new()
            } else {
                format!(" {}", unit.get())
            };
            tr!(
                "Bitte eine ganze Zahl von {min} bis {max}{unit} eingeben.",
                "Please enter a whole number from {min} to {max}{unit}.",
                min = min,
                max = max,
                unit = unit
            )
        }
        other => text_error(path, other, raw).unwrap_or_default(),
    }
}

fn text_error(path: &str, control: &Control, text: &str) -> Option<String> {
    let t = text.trim();
    match control {
        Control::Model { vision } => {
            if t.is_empty() {
                return (!vision).then(|| {
                    tr!("Bitte ein Modell angeben.", "Please enter a model.").to_string()
                });
            }
            let well_formed = t.contains('/')
                && !t.starts_with('/')
                && !t.ends_with('/')
                && !t.chars().any(char::is_whitespace);
            (!well_formed).then(|| {
                tr!(
                    "Modell-IDs haben die Form „anbieter/modell“.",
                    "Model IDs look like \"provider/model\"."
                )
                .to_string()
            })
        }
        Control::Language => {
            let ok = t.is_empty()
                || ((2..=3).contains(&t.len()) && t.chars().all(|c| c.is_ascii_lowercase()));
            (!ok).then(|| {
                tr!(
                    "Bitte einen Sprachcode wie „de“ oder „en“ eingeben oder leer lassen.",
                    "Please enter a language code such as \"en\" or \"de\", or leave it empty."
                )
                .to_string()
            })
        }
        Control::Price => {
            (!t.is_empty() && emberwick_core::config::parse_price(t).is_none()).then(|| {
                tr!(
                    "Bitte einen Preis wie „0,25“ eingeben oder leer lassen.",
                    "Please enter a price such as \"0.25\", or leave it empty."
                )
                .to_string()
            })
        }
        Control::Text { .. } if path == "assistant.providers.#.base_url" => {
            let host = t
                .strip_prefix("https://")
                .or_else(|| t.strip_prefix("http://"))
                .map(|rest| rest.split('/').next().unwrap_or(""));
            match host {
                Some(h) if !h.is_empty() && !t.chars().any(char::is_whitespace) => None,
                _ => Some(
                    tr!(
                        "Bitte eine Adresse wie „https://api.openai.com/v1“ eingeben.",
                        "Please enter an address such as \"https://api.openai.com/v1\"."
                    )
                    .to_string(),
                ),
            }
        }
        Control::Text { .. } if path == "assistant.system_prompt" => None,
        _ => None,
    }
}

/// Turns a key press reported by Slint into a chord like „Strg+Alt+K“ (spelled in the
/// UI language). Empty while only modifiers are held. Keys a chord cannot name are
/// passed through so the field can explain the problem.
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
    let en = i18n::lang() == Lang::En;
    let mut parts = Vec::new();
    if ctrl {
        parts.push(if en { "Ctrl" } else { "Strg" }.to_string());
    }
    if alt {
        parts.push("Alt".to_string());
    }
    if shift {
        parts.push(if en { "Shift" } else { "Umschalt" }.to_string());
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

    fn voice(lang: &str, name: &str) -> emberwick_tts::Voice {
        emberwick_tts::Voice {
            id: format!("onecore:{lang}:{name}"),
            engine: "onecore",
            language: lang.into(),
            name: name.into(),
            gender: emberwick_tts::Gender::Female,
        }
    }

    #[test]
    fn voice_fields_list_the_installed_voices() {
        let mut form = Form::new(&Config::default());
        form.voices = Voices {
            list: vec![
                voice("de-DE", "Katja"),
                voice("en-US", "Zira"),
                voice("de-AT", "Michael"),
                voice("de-DE", "Hedda"),
            ],
            default_de: Some(voice("de-DE", "Katja")),
            default_en: None,
        };
        let labels: Vec<String> = form
            .voices
            .options(Lang::De)
            .into_iter()
            .map(|(_, l)| l)
            .collect();
        assert_eq!(
            labels,
            ["Automatisch (Windows: Katja)", "Hedda", "Katja", "Michael (de-AT)"]
        );
        assert_eq!(form.row("assistant.voice_de", &NoCatalog).choice, 0);
        form.set_choice("assistant.voice_de", 1);
        assert_eq!(form.str_value("assistant.voice_de"), "onecore:de-DE:Hedda");
        assert_eq!(form.row("assistant.voice_de", &NoCatalog).choice, 1);
        form.set_choice("assistant.voice_de", 0);
        assert_eq!(form.str_value("assistant.voice_de"), "");
        assert!(!form.is_dirty());

        form.set_text("assistant.voice_de", "onecore:de-DE:Weg");
        let row = form.row("assistant.voice_de", &NoCatalog);
        assert_eq!((row.choice, row.note_kind), (0, 2), "{row:?}");

        form.voices.list.clear();
        let row = form.row("assistant.voice_en", &NoCatalog);
        assert_eq!(
            form.voices.options(Lang::En)[0].1,
            "Keine Stimme installiert"
        );
        assert_eq!(row.note_kind, 2);

        // Local voices come first; Windows' own then say where they are from.
        let mut george = voice("de-DE", "George");
        george.engine = emberwick_tts::pocket::ENGINE;
        george.id = "pocket:de-DE:george".into();
        form.voices.list = vec![voice("de-DE", "Hedda"), george.clone()];
        form.voices.default_de = Some(george);
        let labels: Vec<String> = form.voices.options(Lang::De).into_iter().map(|(_, l)| l).collect();
        assert_eq!(labels, ["Automatisch (George)", "George", "Hedda · Windows"]);
    }

    #[test]
    fn the_voices_come_from_the_runtime() {
        let answer = serde_json::json!({
            "voices": [
                {"id": "pocket:de-DE:george", "name": "George", "language": "de-DE", "gender": "male", "engine": "pocket"},
                {"id": "onecore:en-US:Aria", "name": "Aria", "language": "en-US", "gender": "female", "engine": "onecore"},
                {"id": "x:de-DE:Neu", "name": "Neu", "language": "de-DE", "gender": "unknown", "engine": "kommt-noch"}
            ],
            "defaults": {"de": "pocket:de-DE:george", "en": "onecore:en-US:Aria"}
        });
        let v = Voices::from_runtime(&answer).unwrap();
        assert_eq!(v.list.len(), 2, "an unknown engine is left out");
        assert_eq!(v.default_de.as_ref().map(|v| v.name.as_str()), Some("George"));
        let _de = emberwick_core::i18n::scoped(Lang::De);
        assert_eq!(v.options(Lang::De)[0].1, "Automatisch (George)");
        assert_eq!(v.options(Lang::En)[0].1, "Automatisch (Windows: Aria)");
        assert_eq!(Voices::from_runtime(&serde_json::json!({"x": 1})), None);
        let none = Voices::from_runtime(&serde_json::json!({"voices": [], "defaults": {"de": null}})).unwrap();
        assert_eq!(none.options(Lang::De)[0].1, "Keine Stimme installiert");
    }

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
        form.set_text("launcher.shortcuts.0", "ctrl+alt+k");
        assert!(form.is_dirty());
        let c = form.config().unwrap();
        assert!(!c.history.enabled);
        assert_eq!(c.ui.theme, emberwick_core::config::Theme::Dark);
        assert_eq!(c.speech.silence_ms, 800);
        assert_eq!(c.launcher.shortcuts, [Shortcut::new("Strg+Alt+K", Press::Tap)]);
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

        form.set_text("circle.shortcuts.0", "Strg+Hyper");
        assert!(form.shortcut_rows(App::Circle)[0].error.contains("Hyper"));
        assert_eq!(form.shortcut_rows(App::Circle)[0].text, "Strg+Hyper");
        assert_eq!(form.config().unwrap().circle.shortcuts, Config::default().circle.shortcuts);
        form.set_text("circle.shortcuts.0", "copilot");
        assert!(form.shortcut_rows(App::Circle)[0].error.is_empty());
        // The only language field is hidden in builds without Whisper.
        assert!(text_error("speech.language", &Control::Language, "Deutsch").is_some());
        assert!(text_error("speech.language", &Control::Language, "de").is_none());
        form.set_text("assistant.providers.0.model", "");
        assert_eq!(
            form.row("assistant.providers.0.model", &NoCatalog).error,
            "Bitte ein Modell angeben."
        );
        form.set_text("assistant.providers.0.vision_model", "");
        assert_eq!(form.row("assistant.providers.0.vision_model", &NoCatalog).error, "");
    }

    #[test]
    fn send_delay_may_not_be_shorter_than_the_sentence_end() {
        let mut form = Form::new(&Config::default());
        form.set_text("speech.silence_ms", "1500");
        assert!(
            form.row("speech.send_after_ms", &NoCatalog)
                .error
                .contains("1500 ms")
        );
        form.set_text("speech.send_after_ms", "1500");
        assert!(!form.has_errors(&NoCatalog));
    }

    #[test]
    fn shortcuts_are_lists_with_a_press_each() {
        let _l = i18n::scoped(Lang::De);
        let mut form = Form::new(&Config::default());
        assert!(!form.has_errors(&NoCatalog));
        let rows = form.shortcut_rows(App::Assistant);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].text.as_str(), rows[0].press, rows[0].copilot), ("Copilot-Taste", Press::Hold, true));
        assert!(rows[0].note.starts_with("Kurz drücken öffnet „Bildschirmsuche“."), "{}", rows[0].note);
        assert!(rows[0].note.contains("Copilot-Taste direkt abfangen"));

        // Another entry: recorded in another spelling, stored in German.
        form.add_shortcut(App::Assistant);
        form.add_shortcut(App::Assistant);
        assert_eq!(form.shortcuts(App::Assistant).len(), 2, "one empty entry at a time");
        form.set_text("assistant.shortcuts.1", "Ctrl+Shift+Space");
        form.set_choice("assistant.shortcuts.1.press", 1);
        assert_eq!(
            form.config().unwrap().assistant.shortcuts[1],
            Shortcut::new("Strg+Umschalt+Leertaste", Press::Hold)
        );
        // An empty entry is not saved.
        form.add_shortcut(App::Assistant);
        assert_eq!(form.config().unwrap().assistant.shortcuts.len(), 2);
        form.set_text("assistant.shortcuts.2", "");

        // The same key and press for two apps: an error at both, and the save bar says where.
        form.set_choice("assistant.shortcuts.0.press", 0);
        let a = form.shortcut_rows(App::Assistant)[0].error.clone();
        let c = form.shortcut_rows(App::Circle)[0].error.clone();
        assert_eq!(a, "Schon für „Bildschirmsuche“ vergeben. Eine andere Taste oder „Gedrückt halten“ wählen.");
        assert!(c.starts_with("Schon für „Assistent“"), "{c}");
        assert!(form.has_errors(&NoCatalog));
        assert_eq!(
            form.shortcut_summary().as_deref(),
            Some("„Copilot-Taste“ (Kurz drücken) ist doppelt vergeben: Assistent › Antworten und Bildschirmsuche.")
        );
        // Also when the other app is off: switching it on must not clash.
        form.set_bool("circle.enabled", false);
        assert!(form.has_errors(&NoCatalog));
        form.set_bool("circle.enabled", true);

        // Removing the entry fixes it; with none left, one empty row stays.
        form.set_text("circle.shortcuts.0", "");
        assert!(!form.has_errors(&NoCatalog));
        let rows = form.shortcut_rows(App::Circle);
        assert_eq!((rows.len(), rows[0].text.as_str()), (1, ""));
        assert!(form.config().unwrap().circle.shortcuts.is_empty());
        // Tapping now opens the assistant; it listens only when nobody holds the key.
        assert!(form.shortcut_rows(App::Assistant)[0].note.starts_with("Dafür muss"));
        form.set_text("circle.shortcuts.0", "copilot");
        form.set_choice("circle.shortcuts.0.press", 1);
        assert!(form.shortcut_rows(App::Assistant)[0]
            .note
            .starts_with("Gedrückt halten öffnet „Bildschirmsuche“; Zuhören"));
    }

    #[test]
    fn launcher_settings_go_to_quick_search_and_its_head() {
        use crate::settings::layout::{Block, blocks};
        let form = Form::new(&Config::default());
        let in_block = |block: Block| -> Vec<&str> {
            form.items
                .iter()
                .filter(|i| blocks(i) == [block])
                .filter_map(|i| match i {
                    Item::Field(f) if f.path.starts_with("launcher.") => Some(f.path.as_str()),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            in_block(Block::Sources),
            [
                "launcher.apps",
                "launcher.files",
                "launcher.notes",
                "launcher.photos",
                "launcher.ask_assistant",
                "launcher.web_search"
            ]
        );
        assert_eq!(in_block(Block::Head(App::Launcher)), ["launcher.enabled"]);
        assert!(form.items.iter().any(|i| matches!(i, Item::Shortcuts(App::Launcher))));
    }

    #[test]
    fn model_notes_tell_whether_images_work() {
        let mut form = Form::new(&Config::default());
        let (model, vision) = ("assistant.providers.0.model", "assistant.providers.0.vision_model");
        assert_eq!(form.row(model, &Fake).note, "Versteht Bilder.");
        assert_eq!(form.row(vision, &Fake).note_kind, 1);
        form.set_text(model, "x/text");
        assert_eq!(form.row(vision, &Fake).note_kind, 2);
        form.set_text(vision, "x/unbekannt");
        assert!(form.row(vision, &Fake).note.contains("Nicht in der Modellliste"));
        assert_eq!(form.row(model, &NoCatalog).note, "");
    }

    fn shown(form: &Form, path: &str) -> bool {
        form.items.iter().any(|i| {
            matches!(i, Item::Field(f) if form.concrete(&f.path) == path) && form.is_shown(i)
        })
    }

    #[test]
    fn providers_are_added_switched_and_edited_one_at_a_time() {
        let _de = i18n::scoped(Lang::De);
        let mut form = Form::new(&Config::default());
        assert_eq!((form.active_index(), form.editing()), (Some(0), Some(0)));
        assert!(shown(&form, "assistant.providers.0.model"));
        assert_eq!(
            form.field("assistant.providers.0.model").unwrap().control,
            Control::Model { vision: false },
            "OpenRouter's models come with a picker"
        );
        assert!(!shown(&form, "assistant.providers.0.base_url"));
        assert!(shown(&form, "assistant.provider.zdr"), "OpenRouter's privacy");

        form.add_provider(NewProvider::Kind(AiService::OpenAi));
        assert_eq!((form.active_index(), form.editing()), (Some(0), Some(1)));
        assert_eq!(form.providers()[1].id, "openai");
        assert!(shown(&form, "assistant.providers.1.base_url"));
        assert!(!shown(&form, "assistant.provider.zdr"));
        assert!(matches!(
            form.field("assistant.providers.1.model").unwrap().control,
            Control::Text { .. }
        ));
        assert!(form.has_errors(&NoCatalog), "no model yet");
        assert_eq!(
            form.row("assistant.providers.1.model", &NoCatalog).error,
            "Bitte ein Modell angeben."
        );
        form.set_text("assistant.providers.1.base_url", "localhost");
        assert!(!form.row("assistant.providers.1.base_url", &NoCatalog).error.is_empty());
        form.set_text("assistant.providers.1.base_url", "http://localhost:1234/v1");
        form.set_text("assistant.providers.1.model", "qwen3-8b");
        form.set_text("assistant.providers.1.prices.input", "0,5 €");
        assert!(form.has_errors(&NoCatalog));
        form.set_text("assistant.providers.1.prices.input", "0,5");
        form.set_text("assistant.providers.1.prices.output", "1.5");
        assert!(!form.has_errors(&NoCatalog));

        form.activate(1);
        let c = form.config().unwrap();
        assert_eq!(c.assistant.active, "openai");
        let p = c.assistant.active_provider().unwrap();
        assert_eq!((p.model.as_str(), p.base_url.as_str()), ("qwen3-8b", "http://localhost:1234/v1"));
        assert_eq!(p.prices.parsed(), Some((0.5, 1.5, None)));
        assert_eq!(
            c.assistant.providers[0].model,
            emberwick_core::config::DEFAULT_MODEL,
            "OpenRouter's model stays"
        );

        // Foundry Local: the app starts it, so no prices and a note on the port.
        form.add_provider(NewProvider::Preset(Preset::FoundryLocal));
        let foundry = form.providers()[2].clone();
        assert_eq!((foundry.id.as_str(), foundry.local_server), ("openai-2", LocalServer::Foundry));
        assert!(shown(&form, "assistant.providers.2.local_server"));
        assert!(!shown(&form, "assistant.providers.2.prices.input"));
        assert!(
            form.row("assistant.providers.2.base_url", &NoCatalog).note.contains("5273"),
            "{:?}",
            form.row("assistant.providers.2.base_url", &NoCatalog)
        );

        // Removing the active one hands over to the first; its key goes on save.
        form.mark_saved();
        form.remove_provider(1);
        assert_eq!(form.providers().len(), 2);
        assert_eq!(form.str_value("assistant.active"), "openrouter");
        assert_eq!(form.removed_providers(), ["openai"]);
        form.discard();
        assert_eq!(form.providers().len(), 3);
        assert_eq!(form.editing(), Some(1), "back on the active one");
    }

    #[test]
    fn the_local_model_shows_under_a_foundry_entry() {
        let mut form = Form::new(&Config::default());
        assert!(!form.is_shown(&Item::LocalModel), "OpenRouter has no local server");
        form.add_provider(NewProvider::Preset(Preset::FoundryLocal));
        assert!(form.is_shown(&Item::LocalModel));
        assert!(!form.is_shown(&Item::ApiKey(KeyCard::Provider)), "nothing to sign in to");
        let entry = form.editing_provider().unwrap();
        assert_eq!(
            (entry.base_url.as_str(), entry.model.as_str()),
            ("http://127.0.0.1:5273/v1", "phi-4-mini"),
            "the preset is complete without a setup"
        );
        let note = form.row("assistant.providers.1.base_url", &NoCatalog).note;
        assert!(note.contains(emberwick_core::app::RUNTIME_DISPLAY_NAME), "{note}");
        form.set_text("assistant.providers.1.base_url", "http://127.0.0.1:9999/v1");
        let row = form.row("assistant.providers.1.base_url", &NoCatalog);
        assert!(row.note.contains("9999") && row.note_kind == 2, "{row:?}");
    }

    #[test]
    fn web_settings_show_what_the_engine_needs() {
        let mut form = Form::new(&Config::default());
        let card = |form: &Form, c: KeyCard| form.is_shown(&Item::ApiKey(c));
        assert!(shown(&form, "assistant.web.enabled"));
        assert!(!shown(&form, "assistant.web.engine"), "off: nothing else");
        form.set_bool("assistant.web.enabled", true);
        assert!(shown(&form, "assistant.web.engine"));
        assert!(!shown(&form, "assistant.web.searxng_url"));
        assert!(!card(&form, KeyCard::Brave));
        let index = |e: SearchEngine| SearchEngine::ALL.iter().position(|x| *x == e).unwrap();
        form.set_choice("assistant.web.engine", index(SearchEngine::Brave));
        assert!(card(&form, KeyCard::Brave) && !card(&form, KeyCard::Tavily));
        form.set_choice("assistant.web.engine", index(SearchEngine::Searxng));
        assert!(shown(&form, "assistant.web.searxng_url"));
        assert!(!card(&form, KeyCard::Searxng) && !shown(&form, "assistant.web.searxng_user"));
        assert!(form.has_errors(&NoCatalog), "SearXNG without an address");
        form.set_text("assistant.web.searxng_url", "https://suche.example.org");
        assert!(!form.has_errors(&NoCatalog));
        let basic = SearxngAuth::ALL.iter().position(|a| *a == SearxngAuth::Basic).unwrap();
        form.set_choice("assistant.web.searxng_auth", basic);
        assert!(card(&form, KeyCard::Searxng) && shown(&form, "assistant.web.searxng_user"));
        assert!(!shown(&form, "assistant.web.searxng_header"));
        let c = form.config().unwrap();
        assert!(c.assistant.web.enabled);
        assert_eq!(c.assistant.web.searxng_auth, SearxngAuth::Basic);
    }

    #[test]
    fn list_paths_reach_into_entries() {
        let mut t = to_table(&Config::default());
        set(&mut t, "assistant.providers.0.name", toml::Value::String("Mein Dienst".into()));
        assert_eq!(
            get(&t, "assistant.providers.0.name").and_then(|v| v.as_str()),
            Some("Mein Dienst")
        );
        set(&mut t, "assistant.providers.7.name", toml::Value::String("x".into()));
        assert_eq!(get(&t, "assistant.providers.7.name"), None, "no entry 7");
        assert_eq!(template("assistant.providers.12.prices.input"), "assistant.providers.#.prices.input");
        assert_eq!(template("assistant.provider.zdr"), "assistant.provider.zdr");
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
        assert_eq!(
            chord_from_key(" ", true, false, true, false),
            "Strg+Umschalt+Leertaste"
        );
        // F8 alone is no valid chord; it is passed through so the field can say why.
        assert_eq!(chord_from_key("\u{F70B}", false, false, false, false), "F8");
        assert_eq!(
            chord_from_key("\u{F71A}", false, false, false, false),
            "F23"
        );
        assert_eq!(
            chord_from_key("\u{11}", true, false, false, false),
            "",
            "modifier only"
        );
        assert_eq!(
            chord_from_key("@", true, true, false, false),
            "Strg+Alt+@",
            "passed through for the error"
        );
    }

    #[test]
    fn english_ui_shows_english_chords_and_stores_german_ones() {
        let _en = i18n::scoped(Lang::En);
        let mut form = Form::new(&Config::default());
        form.set_text("launcher.shortcuts.0", "Ctrl+Shift+Space");
        assert_eq!(
            form.config().unwrap().launcher.shortcuts[0].keys,
            "Strg+Umschalt+Leertaste"
        );
        assert_eq!(form.shortcut_rows(App::Launcher)[0].text, "Ctrl+Shift+Space");
        assert_eq!(form.shortcut_rows(App::Assistant)[0].text, "Copilot key");
        assert_eq!(
            chord_from_key(" ", true, false, true, false),
            "Ctrl+Shift+Space"
        );
        form.set_text("assistant.providers.0.model", "");
        assert_eq!(
            form.row("assistant.providers.0.model", &NoCatalog).error,
            "Please enter a model."
        );
        form.set_text("history.retention_days", "-1");
        assert_eq!(
            form.row("history.retention_days", &NoCatalog).error,
            "Please enter a whole number from 0 to 3650 days."
        );
    }
}
