//! The settings page's field list, derived from the config source (see `build.rs`)
//! plus the hand-written refinements in [`super::overrides`], in the current language.

use emberwick_core::config::App;
use emberwick_core::i18n::{Lang, Text};

use super::overrides::{self, Control};

pub struct StructDef {
    pub name: &'static str,
    pub doc: Text,
    pub fields: &'static [FieldDef],
}

pub struct FieldDef {
    pub name: &'static str,
    pub ty: &'static str,
    pub doc: Text,
}

pub struct ChoiceDef {
    pub name: &'static str,
    /// TOML names in declaration order.
    pub values: &'static [&'static str],
}

include!(concat!(env!("OUT_DIR"), "/config_schema.rs"));

/// TOML value and label of every option of a choice, in the current language.
pub fn choice_options(name: &str) -> Vec<(&'static str, &'static str)> {
    emberwick_core::config::choice_options(name)
        .map(|options| {
            options
                .iter()
                .map(|(toml, label)| (*toml, label.get()))
                .collect()
        })
        .unwrap_or_default()
}

/// Path of the provider list's entries; `#` stands for the entry being edited.
pub const PROVIDER: &str = "assistant.providers.#";

/// The API key cards: the provider being edited, and the search engines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCard {
    Provider,
    Brave,
    Tavily,
    Searxng,
}

/// One editable value.
#[derive(Clone, Debug)]
pub struct Field {
    /// Dotted TOML path, e.g. `assistant.provider.zdr`; [`PROVIDER`] fields carry `#`.
    pub path: String,
    pub label: String,
    pub help: String,
    pub glyph: &'static str,
    pub control: Control,
}

/// What the page shows, in order.
#[derive(Clone, Debug)]
pub enum Item {
    Section {
        key: String,
        title: String,
        help: String,
    },
    /// `key` is a dotted path like a field's, for [`overrides::shown_for`].
    SubSection {
        key: String,
        title: String,
    },
    Field(Field),
    ApiKey(KeyCard),
    /// The AI providers: which one answers, add, edit, remove.
    Providers,
    /// Where the local language model of the entry being edited stands (Foundry Local);
    /// it is installed in {Runtime}.
    LocalModel,
    /// "Verbindung testen" below the search engine's fields.
    WebTest,
    /// An app's shortcuts: a row per entry, then "Weiteres Tastenkürzel".
    Shortcuts(App),
    /// Below the assistant's shortcuts: what the wake word does, with a link to its page.
    WakeLine,
}

pub fn find_struct(name: &str) -> Option<&'static StructDef> {
    STRUCTS.iter().find(|s| s.name == name)
}

pub fn find_choice(name: &str) -> Option<&'static ChoiceDef> {
    CHOICES.iter().find(|c| c.name == name)
}

/// Sections with a page of their own: the wake word (recordings, test, statistics).
const OWN_PAGE: &[&str] = &["wakeword"];

/// All items of the settings page, following the order of the config structs.
pub fn items() -> Vec<Item> {
    let mut out = Vec::new();
    let Some(root) = find_struct("Config") else {
        return out;
    };
    for section in root.fields {
        // Top-level scalars (the schema version) are maintained by the app.
        let Some(def) = find_struct(section.ty) else {
            continue;
        };
        if OWN_PAGE.contains(&section.name) {
            continue;
        }
        let (title, help) = overrides::section(section.name)
            .map(|(t, h)| (t.get().to_string(), h.get().to_string()))
            .unwrap_or_else(|| split_doc(doc(def.doc)));
        out.push(Item::Section {
            key: section.name.to_string(),
            title,
            help,
        });
        push_fields(def, section.name, &mut out);
    }
    out
}

/// A doc comment in the current language; German if the English one is missing,
/// which a test rules out for `config.rs`.
fn doc(text: Text) -> &'static str {
    match text.get() {
        "" => text.of(Lang::De),
        s => s,
    }
}

fn push_fields(def: &StructDef, prefix: &str, out: &mut Vec<Item>) {
    for f in def.fields {
        let path = format!("{prefix}.{}", f.name);
        // The list is one card; below it the fields of the entry being edited.
        if path == "assistant.providers"
            && let Some(entry) = f
                .ty
                .strip_prefix("Vec<")
                .and_then(|t| t.strip_suffix('>'))
                .and_then(find_struct)
        {
            out.push(Item::Providers);
            out.push(Item::SubSection {
                key: PROVIDER.into(),
                title: String::new(),
            });
            out.push(Item::ApiKey(KeyCard::Provider));
            push_fields(entry, PROVIDER, out);
            continue;
        }
        if let Some(app) = App::ALL
            .into_iter()
            .find(|a| path == format!("{}.shortcuts", a.section()))
        {
            out.push(Item::Shortcuts(app));
            if app == App::Assistant {
                out.push(Item::WakeLine);
            }
            continue;
        }
        if let Some(nested) = find_struct(f.ty) {
            let title = overrides::section(&path)
                .map(|(t, _)| t.get().to_string())
                .unwrap_or_else(|| split_doc(doc(nested.doc)).0);
            out.push(Item::SubSection {
                key: path.clone(),
                title,
            });
            push_fields(nested, &path, out);
            if path == "assistant.web" {
                out.push(Item::WebTest);
            }
            continue;
        }
        let ov = overrides::field(&path);
        if ov.hidden {
            continue;
        }
        let Some(control) = ov.control.clone().or_else(|| infer_control(f.ty)) else {
            emberwick_core::warn!(
                "Einstellung {path} hat einen Typ ohne Eingabefeld: {}",
                f.ty
            );
            continue;
        };
        let field_doc = doc(f.doc);
        let (doc_label, doc_help) = split_doc(field_doc);
        let label = ov.label.map(|l| l.get().to_string()).unwrap_or_else(|| {
            if doc_label.is_empty() {
                humanize(f.name)
            } else {
                doc_label.clone()
            }
        });
        let help = ov.help.map(|h| h.get().to_string()).unwrap_or_else(|| {
            // The first sentence is the label unless an override replaced it; a first
            // sentence of one or two words ("Zeichenvorrat.") is a title either way.
            if ov.label.is_none() || doc_label.split_whitespace().count() <= 2 {
                doc_help
            } else {
                field_doc.trim().to_string()
            }
        });
        // Every module switch reads the same, here and in the runtime manager.
        let module = path
            .strip_prefix("runtime.")
            .and_then(|p| p.strip_suffix(".enabled"))
            .and_then(emberwick_models::modules::Module::by_id);
        let (label, help) = match module {
            Some(m) => (
                emberwick_models::modules::Module::switch_label().to_string(),
                m.switch_help(),
            ),
            None => (label, help),
        };
        let cards: &[KeyCard] = match path.as_str() {
            "assistant.web.engine" => &[KeyCard::Brave, KeyCard::Tavily],
            "assistant.web.searxng_header" => &[KeyCard::Searxng],
            _ => &[],
        };
        let local = path == "assistant.providers.#.local_server";
        out.push(Item::Field(Field {
            path,
            label,
            help,
            glyph: ov.glyph,
            control,
        }));
        out.extend(cards.iter().map(|c| Item::ApiKey(*c)));
        if local {
            out.push(Item::LocalModel);
        }
    }
}

fn infer_control(ty: &str) -> Option<Control> {
    const NONE: Text = Text::new("", "");
    match ty {
        "bool" => Some(Control::Switch),
        "String" => Some(Control::Text {
            placeholder: NONE,
            multiline: false,
        }),
        "u8" | "u16" | "u32" | "u64" | "usize" => Some(Control::Number {
            min: 0,
            max: u32::MAX as i64,
            unit: NONE,
        }),
        "i8" | "i16" | "i32" | "i64" | "isize" => Some(Control::Number {
            min: i32::MIN as i64,
            max: i32::MAX as i64,
            unit: NONE,
        }),
        other => find_choice(other).map(|c| Control::Choice(c.name)),
    }
}

/// Splits a doc comment into its first sentence (without the full stop) and the rest.
pub fn split_doc(doc: &str) -> (String, String) {
    let doc = doc.trim();
    let chars: Vec<char> = doc.chars().collect();
    for i in 0..chars.len() {
        if chars[i] != '.' || chars.get(i + 1) != Some(&' ') {
            continue;
        }
        let before: String = chars[..i].iter().collect();
        let word = before.rsplit([' ', '(']).next().unwrap_or("");
        // "z. B.", "bzw.", "e.g." and other abbreviations do not end a sentence.
        let abbreviation = word.chars().count() <= 2
            || [
                "bzw", "ca", "usw", "evtl", "inkl", "ggf", "vgl", "Nr", "max", "min", "e.g", "i.e",
                "etc", "vs",
            ]
            .contains(&word);
        if abbreviation {
            continue;
        }
        let rest: String = chars[i + 1..].iter().collect();
        return (before.trim().to_string(), rest.trim().to_string());
    }
    (doc.trim_end_matches('.').trim().to_string(), String::new())
}

fn humanize(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::config::{self, Config};

    // Relative to the inline module `tests` of settings/schema.rs.
    #[path = "../../../../build/schema.rs"]
    #[allow(dead_code)]
    mod parser;

    fn default_table() -> toml::Table {
        match toml::Value::try_from(Config::default()).unwrap() {
            toml::Value::Table(t) => t,
            _ => unreachable!(),
        }
    }

    fn lookup<'a>(table: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
        super::super::form::get(table, &path.replace('#', "0"))
    }

    #[test]
    fn every_field_exists_in_the_serialized_config() {
        let table = default_table();
        let fields: Vec<Field> = items()
            .into_iter()
            .filter_map(|i| match i {
                Item::Field(f) => Some(f),
                _ => None,
            })
            .collect();
        assert!(fields.len() >= 20, "only {} fields", fields.len());
        for f in &fields {
            let value = lookup(&table, &f.path).unwrap_or_else(|| panic!("{} missing", f.path));
            let ok = match &f.control {
                Control::Switch => value.is_bool(),
                Control::Number { .. } => value.is_integer(),
                Control::Choice(_)
                | Control::Text { .. }
                | Control::Model { .. }
                | Control::Language
                | Control::Price
                | Control::Voice(_)
                | Control::LocalProvider => value.is_str(),
            };
            assert!(
                ok,
                "{}: control {:?} does not fit {value:?}",
                f.path, f.control
            );
            assert!(!f.label.is_empty(), "{} has no label", f.path);
        }
    }

    #[test]
    fn every_serialized_value_has_a_field() {
        // Catches fields the parser missed, e.g. after a change in config.rs' layout.
        let table = default_table();
        let paths: Vec<String> = items()
            .into_iter()
            .filter_map(|i| match i {
                Item::Field(f) => Some(f.path),
                _ => None,
            })
            .collect();
        fn walk(prefix: &str, t: &toml::Table, out: &mut Vec<String>) {
            for (k, v) in t {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                match v {
                    toml::Value::Table(inner) => walk(&path, inner, out),
                    // A list of tables: its entries share one set of fields.
                    toml::Value::Array(a) if a.first().is_some_and(toml::Value::is_table) => {
                        if let Some(toml::Value::Table(first)) = a.first() {
                            walk(&format!("{path}.#"), first, out);
                        }
                    }
                    _ => out.push(path),
                }
            }
        }
        let mut all = Vec::new();
        walk("", &table, &mut all);
        let items = items();
        let listed = |path: &str| {
            items.iter().any(|i| {
                matches!(i, Item::Shortcuts(app) if path.starts_with(&format!("{}.shortcuts.", app.section())))
            })
        };
        for path in all.iter().filter(|p| p.contains('.')) {
            let hidden = overrides::field(path).hidden
                || listed(path)
                || OWN_PAGE.iter().any(|s| path.starts_with(&format!("{s}.")));
            assert!(
                hidden || paths.contains(path),
                "{path} has no settings field"
            );
        }
    }

    #[test]
    fn choices_match_the_real_enums() {
        fn check<T: Copy + std::fmt::Debug>(name: &str, all: &[T], toml: fn(T) -> &'static str) {
            let def = find_choice(name).unwrap_or_else(|| panic!("{name} not parsed"));
            let real: Vec<&str> = all.iter().map(|v| toml(*v)).collect();
            assert_eq!(def.values, real.as_slice(), "{name}");
            let options: Vec<&str> = choice_options(name).iter().map(|(t, _)| *t).collect();
            assert_eq!(
                options, real,
                "{name}: labels from emberwick_core::config::choice_options"
            );
        }
        check("Press", config::Press::ALL, config::Press::as_str);
        check(
            "AiService",
            config::AiService::ALL,
            config::AiService::as_str,
        );
        check(
            "ReasoningEffort",
            config::ReasoningEffort::ALL,
            config::ReasoningEffort::as_str,
        );
        check(
            "ScreenContext",
            config::ScreenContext::ALL,
            config::ScreenContext::as_str,
        );
        check(
            "DataCollection",
            config::DataCollection::ALL,
            config::DataCollection::as_str,
        );
        check(
            "SpeechEngineKind",
            config::SpeechEngineKind::ALL,
            config::SpeechEngineKind::as_str,
        );
        check(
            "OcrEngineKind",
            config::OcrEngineKind::ALL,
            config::OcrEngineKind::as_str,
        );
        check("Charset", config::Charset::ALL, config::Charset::as_str);
        check(
            "LensHandoff",
            config::LensHandoff::ALL,
            config::LensHandoff::as_str,
        );
        check("Theme", config::Theme::ALL, config::Theme::as_str);
        check(
            "UiLanguage",
            config::UiLanguage::ALL,
            config::UiLanguage::as_str,
        );
        check(
            "EmbedModelKind",
            config::EmbedModelKind::ALL,
            config::EmbedModelKind::as_str,
        );
        check(
            "ReadAloud",
            config::ReadAloud::ALL,
            config::ReadAloud::as_str,
        );
        check(
            "WakeSensitivity",
            config::WakeSensitivity::ALL,
            config::WakeSensitivity::as_str,
        );
        check(
            "IndexSpeed",
            config::IndexSpeed::ALL,
            config::IndexSpeed::as_str,
        );
        check(
            "LocalServer",
            config::LocalServer::ALL,
            config::LocalServer::as_str,
        );
        check(
            "SearchEngine",
            config::SearchEngine::ALL,
            config::SearchEngine::as_str,
        );
        check(
            "SearxngAuth",
            config::SearxngAuth::ALL,
            config::SearxngAuth::as_str,
        );
        assert_eq!(CHOICES.len(), 18, "a new choice needs a check here");
    }

    #[test]
    fn every_config_doc_has_an_english_version() {
        // Only the structs behind `Config` reach the page; helper types are internal.
        fn reachable(name: &str, out: &mut Vec<&'static StructDef>) {
            if let Some(s) = find_struct(name)
                && !out.iter().any(|o| o.name == s.name)
            {
                out.push(s);
                for f in s.fields {
                    reachable(f.ty, out);
                }
            }
        }
        let mut structs = Vec::new();
        reachable("Config", &mut structs);
        assert!(structs.len() > 8, "{}", structs.len());
        for s in structs {
            assert!(
                !s.doc.en.is_empty() || s.doc.de.is_empty(),
                "{}: no `en:` doc",
                s.name
            );
            for f in s.fields {
                assert!(
                    !f.doc.en.is_empty() || f.doc.de.is_empty(),
                    "{}.{}: no `en:` doc",
                    s.name,
                    f.name
                );
            }
        }
    }

    #[test]
    fn the_page_is_complete_in_both_languages() {
        let de = items();
        let en = {
            let _en = emberwick_core::i18n::scoped(Lang::En);
            items()
        };
        assert_eq!(de.len(), en.len());
        let text = |i: &Item| match i {
            Item::Section { title, help, .. } => (title.clone(), help.clone()),
            Item::SubSection { title, .. } => (title.clone(), String::new()),
            Item::Field(f) => (f.label.clone(), f.help.clone()),
            Item::ApiKey(_)
            | Item::Providers
            | Item::LocalModel
            | Item::WebTest
            | Item::Shortcuts(_)
            | Item::WakeLine => (String::new(), String::new()),
        };
        let mut same = Vec::new();
        for (d, e) in de.iter().zip(&en) {
            let ((dl, dh), (el, eh)) = (text(d), text(e));
            assert_eq!(dl.is_empty(), el.is_empty(), "{dl} / {el}");
            assert_eq!(dh.is_empty(), eh.is_empty(), "{dh} / {eh}");
            if !dl.is_empty() && dl == el {
                same.push(dl);
            }
        }
        // Names that read the same in both languages.
        same.retain(|s| {
            !["Anthropic", "OpenRouter", "Apps", "Name", emberwick_core::app::RUNTIME_DISPLAY_NAME]
                .contains(&s.as_str())
        });
        assert!(same.is_empty(), "untranslated: {same:?}");
        let field = |items: &[Item], path: &str| {
            items.iter().find_map(|i| match i {
                Item::Field(f) if f.path == path => Some(f.clone()),
                _ => None,
            })
        };
        assert_eq!(field(&en, "general.language").unwrap().label, "Language");
        assert!(
            field(&en, "ocr.charset")
                .unwrap()
                .help
                .starts_with("\"Latin\"")
        );
    }

    #[test]
    fn parser_reads_structs_fields_and_choices() {
        let src = r#"
/// Abschnitt.
/// en: Section.
#[derive(Debug)]
#[serde(default)]
pub struct Demo {
    /// Erster Satz. Zweiter Satz,
    /// über zwei Zeilen.
    /// en: First sentence. Second
    /// sentence.
    pub flag: bool,
    pub count: u32,
    /// Nur Deutsch.
    pub mode: Mode,
}

impl Default for Demo { fn default() -> Self { todo!() } }

choice!(
    /// Mode.
    Mode {
        Fast = "fast" / Text::new("Schnell", "Fast"),
        Slow = "slow" / Text::new(
            "Langsam (genau)",
            "Slow = exact",
        ),
        Other = "other" / SOME_CONST,
    }
);
"#;
        let s = parser::parse(src);
        assert_eq!(s.structs.len(), 1);
        let demo = &s.structs[0];
        assert_eq!(
            (
                demo.name.as_str(),
                demo.doc.de.as_str(),
                demo.doc.en.as_str()
            ),
            ("Demo", "Abschnitt.", "Section.")
        );
        assert_eq!(demo.fields.len(), 3);
        assert_eq!(
            demo.fields[0].doc.de,
            "Erster Satz. Zweiter Satz, über zwei Zeilen."
        );
        assert_eq!(demo.fields[0].doc.en, "First sentence. Second sentence.");
        assert_eq!(demo.fields[1].doc, parser::Doc::default());
        assert_eq!(
            (
                demo.fields[2].doc.de.as_str(),
                demo.fields[2].doc.en.as_str()
            ),
            ("Nur Deutsch.", "")
        );
        assert_eq!(demo.fields[2].ty, "Mode");
        assert_eq!(s.choices[0].values, ["fast", "slow", "other"]);
        let code = parser::to_rust(&s);
        assert!(code.contains("pub static STRUCTS"));
        assert!(
            code.contains(r#"doc: Text::new("Abschnitt.", "Section.")"#),
            "{code}"
        );
    }
    #[test]
    fn the_provider_list_comes_with_a_key_card_and_the_entry_fields() {
        let items = items();
        let at = items
            .iter()
            .position(|i| matches!(i, Item::Providers))
            .expect("provider list");
        assert!(matches!(&items[at + 1], Item::SubSection { key, .. } if key == PROVIDER));
        assert!(matches!(items[at + 2], Item::ApiKey(KeyCard::Provider)));
        let fields: Vec<&str> = items
            .iter()
            .filter_map(|i| match i {
                Item::Field(f) if f.path.starts_with(PROVIDER) => Some(f.path.as_str()),
                _ => None,
            })
            .collect();
        for name in ["name", "base_url", "model", "vision_model", "local_server", "prices.input"] {
            assert!(fields.contains(&format!("{PROVIDER}.{name}").as_str()), "{name}");
        }
        // Chosen by the list and by the app, never typed.
        for hidden in ["assistant.active", "assistant.providers.#.id", "assistant.providers.#.kind"] {
            assert!(!fields.contains(&hidden), "{hidden}");
        }
        let cards: Vec<KeyCard> = items
            .iter()
            .filter_map(|i| match i {
                Item::ApiKey(c) => Some(*c),
                _ => None,
            })
            .collect();
        assert_eq!(
            cards,
            [KeyCard::Provider, KeyCard::Brave, KeyCard::Tavily, KeyCard::Searxng]
        );
    }

    #[test]
    fn doc_sentences_split_at_real_sentence_ends() {
        assert_eq!(
            split_doc("Zusätzliches Tastenkürzel, z. B. „Strg+Alt+Leertaste“. Leer = aus."),
            (
                "Zusätzliches Tastenkürzel, z. B. „Strg+Alt+Leertaste“".into(),
                "Leer = aus.".into()
            )
        );
        assert_eq!(
            split_doc("Mit Windows starten."),
            ("Mit Windows starten".into(), String::new())
        );
    }

    #[test]
    fn help_does_not_repeat_a_title() {
        let items = items();
        let help = |path: &str| {
            items
                .iter()
                .find_map(|i| match i {
                    Item::Field(f) if f.path == path => Some(f.help.clone()),
                    _ => None,
                })
                .unwrap()
        };
        // Hidden in builds without Whisper: nothing to choose.
        if emberwick_speech::engine::EngineKind::Whisper.is_available() {
            assert!(
                help("speech.engine").starts_with("Parakeet"),
                "{}",
                help("speech.engine")
            );
        }
        assert!(help("ocr.charset").starts_with("„Lateinisch“"));
        assert!(
            split_doc("Additional shortcut, e.g. Ctrl+K. Empty = off.")
                .0
                .ends_with("Ctrl+K")
        );
        assert!(
            help("history.enabled").is_empty()
                || !help("history.enabled").starts_with("Unterhaltungen speichern")
        );
    }
}
