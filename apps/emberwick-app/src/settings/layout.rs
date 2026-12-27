//! Which page shows which setting (`docs/ui-plan.md`, 4.3 and 10.1). Every setting has
//! exactly one home: a block of rows on one page of the app, a page of the app with its
//! own controls, or a page of {Runtime}.

use emberwick_core::config::App;

use super::schema::Item;
use crate::page;

/// A list of settings rows on one page. The pages bind them in `ui/settings.slint`
/// (`SettingsState.*-rows`); the headings between them are part of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Block {
    /// The top of an app's page: its switch and its shortcuts (the assistant's on Antworten,
    /// with a line about the wake word). A new app gets the same head.
    Head(App),
    /// Assistent › Verlauf: the collapsed section "Einstellungen".
    History,
    /// Assistent › Antworten: providers, web search, privacy, system prompt.
    Answers,
    /// Assistent › Sprache: "Spracheingabe", what dictation does with silence.
    Dictation,
    /// Assistent › Sprache: "Vorlesen", voices and rate.
    ReadAloud,
    /// Bildschirmsuche.
    Screen,
    /// Schnellsuche: "Was gefunden wird".
    Sources,
    /// Allgemein: "Hintergrund", with the Copilot key's hook.
    Background,
    /// Allgemein: "Darstellung".
    Look,
}

impl Block {
    pub const ALL: [Block; 11] = [
        Block::Head(App::Assistant),
        Block::Head(App::Circle),
        Block::Head(App::Launcher),
        Block::History,
        Block::Answers,
        Block::Dictation,
        Block::ReadAloud,
        Block::Screen,
        Block::Sources,
        Block::Background,
        Block::Look,
    ];

    /// The page (`page::*`) the block is on; the pages bind their blocks in Slint.
    #[cfg(test)]
    pub fn page(self) -> i32 {
        match self {
            Block::Head(App::Assistant) => page::ANSWERS,
            Block::Head(App::Circle) => page::SCREEN,
            Block::Head(App::Launcher) => page::SEARCH,
            Block::History => page::HISTORY,
            Block::Answers => page::ANSWERS,
            Block::Dictation | Block::ReadAloud => page::SPEECH,
            Block::Screen => page::SCREEN,
            Block::Sources => page::SEARCH,
            Block::Background | Block::Look => page::GENERAL,
        }
    }
}

/// Where a setting lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// Rows of a block.
    Block(Block),
    /// A page of the app with controls of its own (the wake word page).
    Page(i32),
    /// A page of {Runtime} (its `--page` id): module switches and what the runtime uses
    /// for every program.
    Runtime(&'static str),
    /// Set by the app, never typed: the schema version, and the ids the provider list
    /// keeps.
    Internal,
    /// No home: a test fails.
    None,
}

/// The home of the setting or sub-section at a dotted path (`assistant.providers.#.model`).
pub fn home(path: &str) -> Home {
    match path {
        "schema_version" | "assistant.active" | "assistant.providers.#.id"
        | "assistant.providers.#.kind" => return Home::Internal,
        // What the assistant does with its voice: next to dictation, not between
        // provider and system prompt.
        "assistant.read_aloud" | "assistant.voice_de" | "assistant.voice_en"
        | "assistant.speech_rate" => return Home::Block(Block::ReadAloud),
        "speech.silence_ms" | "speech.send_after_ms" => return Home::Block(Block::Dictation),
        // The runtime uses the character set for `ocr.recognize` too.
        "ocr.charset" => return Home::Runtime("ocr"),
        // Models and their variants are chosen in one place, next to the downloads.
        "runtime.languages" | "runtime.embed.model" | "speech.engine" => {
            return Home::Runtime("modelle");
        }
        // Whisper only, hidden until a build has it (Q2).
        "speech.language" => return Home::Runtime("stt"),
        "runtime.index.speed" => return Home::Runtime("index"),
        // Foundry Local's idle time, next to unloading it.
        "runtime.llm" | "runtime.llm.enabled" | "runtime.llm.idle_s" => return Home::Runtime("sprachmodell"),
        "general.autostart" => return Home::Block(Block::Background),
        "general.language" | "ui.theme" => return Home::Block(Block::Look),
        _ => {}
    }
    for app in App::ALL {
        let s = app.section();
        let list = format!("{s}.shortcuts");
        if path == format!("{s}.enabled") || path == list || path.starts_with(&format!("{list}.")) {
            return Home::Block(Block::Head(app));
        }
    }
    // Every module's switch and idle time: on its page in {Runtime}, one switch for all
    // programs (5.3).
    if let Some((module, field)) = path.strip_prefix("runtime.").and_then(|p| p.split_once('.'))
        && let Some(m) = emberwick_models::modules::Module::by_id(module)
        && matches!(field, "enabled" | "idle_s")
    {
        return Home::Runtime(m.id);
    }
    let under = |prefix: &str| {
        path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    const TABLE: &[(&str, Home)] = &[
        ("hotkeys", Home::Block(Block::Background)),
        ("launcher", Home::Block(Block::Sources)),
        ("assistant", Home::Block(Block::Answers)),
        ("history", Home::Block(Block::History)),
        ("ocr", Home::Block(Block::Screen)),
        ("circle", Home::Block(Block::Screen)),
        ("wakeword", Home::Page(page::WAKEWORD)),
    ];
    TABLE
        .iter()
        .find(|(prefix, _)| under(prefix))
        .map_or(Home::None, |(_, home)| *home)
}

/// The blocks an item is shown in: one for a setting the app shows, none for the
/// others and for the top-level headings, which the pages bring themselves.
pub fn blocks(item: &Item) -> &'static [Block] {
    let key = match item {
        Item::Section { .. } => return &[],
        Item::SubSection { key, .. } => key.as_str(),
        Item::Field(f) => f.path.as_str(),
        Item::ApiKey(_) | Item::Providers | Item::LocalModel | Item::WebTest => return &[Block::Answers],
        Item::Shortcuts(app) => return block_slice(Block::Head(*app)),
        Item::WakeLine => return block_slice(Block::Head(App::Assistant)),
    };
    match home(key) {
        Home::Block(block) => block_slice(block),
        _ => &[],
    }
}

fn block_slice(block: Block) -> &'static [Block] {
    let i = Block::ALL.iter().position(|b| *b == block).unwrap_or(0);
    std::slice::from_ref(&Block::ALL[i])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::form::template;
    use crate::settings::schema;
    use emberwick_core::config::{Config, Provider};

    /// Dotted paths of every value of a config, entries of lists as `#`.
    fn leaves(value: &toml::Value, prefix: &str, out: &mut Vec<String>) {
        match value {
            toml::Value::Table(t) => {
                for (k, v) in t {
                    let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    leaves(v, &path, out);
                }
            }
            toml::Value::Array(a) if a.iter().all(toml::Value::is_table) && !a.is_empty() => {
                for v in a {
                    leaves(v, &format!("{prefix}.#"), out);
                }
            }
            _ => out.push(prefix.to_string()),
        }
    }

    fn every_setting() -> Vec<String> {
        let mut config = Config::default();
        config.assistant.providers.push(Provider::default());
        let value = toml::Value::try_from(&config).unwrap();
        let mut out = Vec::new();
        leaves(&value, "", &mut out);
        out.sort();
        out.dedup();
        out
    }

    /// Every setting of config.rs has exactly one home; a setting {Runtime} shows is in no
    /// block of the app, and one the app shows is in exactly one block, on one page.
    #[test]
    fn every_setting_maps_to_exactly_one_page() {
        let settings = every_setting();
        assert!(settings.len() > 60, "{}", settings.len());
        let items = schema::items();
        for path in &settings {
            let home = home(&template(path));
            assert_ne!(home, Home::None, "{path} has no page");
            let shown_in: Vec<Block> = items
                .iter()
                .filter(|i| match i {
                    Item::Field(f) => f.path == template(path),
                    // The list shows every value of its entries.
                    Item::Shortcuts(app) => path.starts_with(&format!("{}.shortcuts.", app.section())),
                    _ => false,
                })
                .flat_map(|i| blocks(i).iter().copied())
                .collect();
            match home {
                Home::Block(block) => assert_eq!(shown_in, [block], "{path}"),
                Home::Runtime(page) => {
                    assert!(!page.is_empty(), "{path}");
                    assert!(shown_in.is_empty(), "{path} is in {{Runtime}} and in the app");
                }
                Home::Page(_) | Home::Internal => assert!(shown_in.is_empty(), "{path}"),
                Home::None => unreachable!(),
            }
        }
        // Every block has something to show.
        for block in Block::ALL {
            assert!(
                items.iter().any(|i| matches!(i, Item::Field(_)) && blocks(i) == [block]),
                "{block:?} is empty"
            );
        }
    }

    #[test]
    fn settings_land_where_the_plan_puts_them() {
        let at = |path: &str| home(path);
        assert_eq!(at("history.enabled"), Home::Block(Block::History));
        assert_eq!(at("assistant.providers.#.model"), Home::Block(Block::Answers));
        assert_eq!(at("assistant.web.engine"), Home::Block(Block::Answers));
        assert_eq!(at("assistant.read_aloud"), Home::Block(Block::ReadAloud));
        assert_eq!(at("assistant.voice_de"), Home::Block(Block::ReadAloud));
        assert_eq!(at("assistant.speech_rate"), Home::Block(Block::ReadAloud));
        assert_eq!(at("speech.silence_ms"), Home::Block(Block::Dictation));
        assert_eq!(at("ocr.engine"), Home::Block(Block::Screen));
        assert_eq!(at("circle.lens_handoff"), Home::Block(Block::Screen));
        assert_eq!(at("launcher.photos"), Home::Block(Block::Sources));
        assert_eq!(at("assistant.enabled"), Home::Block(Block::Head(App::Assistant)));
        assert_eq!(at("circle.enabled"), Home::Block(Block::Head(App::Circle)));
        assert_eq!(at("launcher.shortcuts.#.press"), Home::Block(Block::Head(App::Launcher)));
        assert_eq!(at("hotkeys.hook_fallback"), Home::Block(Block::Background));
        assert_eq!(blocks(&Item::Shortcuts(App::Circle)), [Block::Head(App::Circle)]);
        assert_eq!(Block::Head(App::Launcher).page(), page::SEARCH);
        assert_eq!(at("general.autostart"), Home::Block(Block::Background));
        assert_eq!(at("ui.theme"), Home::Block(Block::Look));
        assert_eq!(at("wakeword.only_on_ac"), Home::Page(page::WAKEWORD));
        assert_eq!(at("ocr.charset"), Home::Runtime("ocr"));
        assert_eq!(at("runtime.embed.model"), Home::Runtime("modelle"));
        assert_eq!(at("runtime.index.speed"), Home::Runtime("index"));
        assert_eq!(at("runtime.llm.idle_s"), Home::Runtime("sprachmodell"));
        assert_eq!(at("runtime.llm.enabled"), Home::Runtime("sprachmodell"));
        assert_eq!(at("runtime.photos.enabled"), Home::Runtime("photos"));
        assert_eq!(at("runtime.wakeword.idle_s"), Home::Runtime("wakeword"));
        assert_eq!(at("runtime.stt.enabled"), Home::Runtime("stt"));
        assert_eq!(blocks(&Item::Providers), [Block::Answers]);
        assert_eq!(blocks(&Item::ApiKey(schema::KeyCard::Brave)), [Block::Answers]);
        assert_eq!(blocks(&Item::LocalModel), [Block::Answers]);
        assert_eq!(Block::ReadAloud.page(), page::SPEECH);
    }
}
