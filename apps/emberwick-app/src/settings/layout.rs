//! Which page shows which setting: every feature has a tab with its own settings and,
//! below them, the runtime module other programs can use.

use emberwick_core::app::RUNTIME_DISPLAY_NAME;
use emberwick_core::tr;

use super::schema::Item;

/// A list of settings rows on one page. The pages bind them in `ui/settings.slint`
/// (`SettingsState.*-rows`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Block {
    /// Allgemein: shortcuts, appearance, language and start.
    General,
    Assistant,
    Screen,
    ScreenShare,
    Speech,
    SpeechShare,
    Tts,
    TtsShare,
    WakeShare,
    /// Suche: the launcher's settings.
    Launcher,
    /// Suche: how fast notes are read.
    Search,
    SearchShare,
    /// Fotos: how fast photos are read.
    Photos,
    PhotosShare,
}

impl Block {
    pub const ALL: [Block; 14] = [
        Block::General,
        Block::Assistant,
        Block::Screen,
        Block::ScreenShare,
        Block::Speech,
        Block::SpeechShare,
        Block::Tts,
        Block::TtsShare,
        Block::WakeShare,
        Block::Launcher,
        Block::Search,
        Block::SearchShare,
        Block::Photos,
        Block::PhotosShare,
    ];

    /// The runtime module of a feature: the block starts with a heading that says
    /// what the switch below does.
    pub fn is_share(self) -> bool {
        matches!(
            self,
            Block::ScreenShare
                | Block::SpeechShare
                | Block::TtsShare
                | Block::WakeShare
                | Block::SearchShare
                | Block::PhotosShare
        )
    }

    /// Help under the runtime heading of a share block.
    pub fn share_help(self) -> String {
        let runtime = RUNTIME_DISPLAY_NAME;
        match self {
            Block::ScreenShare => tr!(
                "Die {runtime} stellt die Texterkennung auch anderen Programmen auf diesem Gerät bereit, etwa eigenen Skripten.",
                "The {runtime} offers text recognition to other programs on this device too, such as your own scripts.",
                runtime = runtime
            ),
            Block::SpeechShare => tr!(
                "Die {runtime} stellt die Spracherkennung auch anderen Programmen auf diesem Gerät bereit.",
                "The {runtime} offers speech recognition to other programs on this device too.",
                runtime = runtime
            ),
            Block::TtsShare => tr!(
                "Die {runtime} stellt die Sprachausgabe auch anderen Programmen auf diesem Gerät bereit. Die eigenen Stimmen laufen nur in ihr.",
                "The {runtime} offers speech output to other programs on this device too. The own voices run only in it.",
                runtime = runtime
            ),
            Block::WakeShare => tr!(
                "Deine Weckwörter liegen in der {runtime}. Jedes Programm, auch der Assistent, braucht deine Zustimmung, um davon zu erfahren, und eine zweite für das, was du danach sagst; beides verwaltest du in {runtime} unter „Programme“. Das Mikrofon ist nur offen, solange ein Programm zuhört.",
                "Your wake words live in the {runtime}. Every program, the assistant too, needs your consent to be told about one, and a second one for what you say after it; you manage both in {runtime} under Programs. The microphone is only open while a program listens.",
                runtime = runtime
            ),
            Block::SearchShare => tr!(
                "Die Notizsuche läuft in der {runtime}; andere Programme können sie mitbenutzen, sehen aber nur Ordner, die du ihnen freigibst. Sie braucht die Einbettungen, die Texte in Vektoren umwandeln.",
                "The notes search runs in the {runtime}; other programs can use it too, but only see folders you share with them. It needs the embeddings, which turn texts into vectors.",
                runtime = runtime
            ),
            Block::PhotosShare => tr!(
                "Die Fotosuche läuft in der {runtime}; andere Programme können sie mitbenutzen, sehen aber nur Ordner, die du ihnen freigibst.",
                "The photo search runs in the {runtime}; other programs can use it too, but only see folders you share with them.",
                runtime = runtime
            ),
            _ => String::new(),
        }
    }
}

/// Settings only {Runtime} shows: the embedding model is chosen on its page Models, next
/// to the models themselves (`docs/ui-plan.md`, 10.1).
pub const IN_RUNTIME: &[&str] = &["runtime.embed.model"];

/// The blocks an item is shown in; none for headings a page replaces with its title and
/// for settings of [`IN_RUNTIME`].
pub fn blocks(item: &Item) -> &'static [Block] {
    let key = match item {
        Item::Section { key, .. } | Item::SubSection { key, .. } => key.as_str(),
        Item::Field(f) => f.path.as_str(),
        Item::ApiKey(_) | Item::Providers | Item::FoundrySetup => return &[Block::Assistant],
    };
    if IN_RUNTIME.contains(&key) {
        return &[];
    }
    match key {
        // When and how the assistant reads aloud: on the speech output page until the
        // assistant gets its own speech page.
        "assistant.read_aloud"
        | "assistant.voice_de"
        | "assistant.voice_en"
        | "assistant.speech_rate" => return &[Block::Tts],
        // One setting for notes and photos, shown on both tabs.
        "runtime.index.speed" => return &[Block::Search, Block::Photos],
        // The page title says it.
        "assistant" | "speech" | "tts" | "runtime" => return &[],
        _ => {}
    }
    let under = |prefix: &str| {
        key == prefix
            || key
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    const TABLE: &[(&str, Block)] = &[
        ("hotkeys", Block::General),
        ("ui", Block::General),
        ("general", Block::General),
        ("launcher", Block::Launcher),
        ("assistant", Block::Assistant),
        ("history", Block::Assistant),
        ("speech", Block::Speech),
        ("tts", Block::Tts),
        ("ocr", Block::Screen),
        ("circle", Block::Screen),
        ("runtime.ocr", Block::ScreenShare),
        ("runtime.stt", Block::SpeechShare),
        ("runtime.tts", Block::TtsShare),
        ("runtime.wakeword", Block::WakeShare),
        ("runtime.embed", Block::SearchShare),
        ("runtime.index", Block::SearchShare),
        ("runtime.photos", Block::PhotosShare),
    ];
    TABLE
        .iter()
        .find(|(prefix, _)| under(prefix))
        .map_or(&[], |(_, block)| std::slice::from_ref(block))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::schema;

    #[test]
    fn every_setting_has_a_page() {
        for item in schema::items() {
            if let Item::Field(f) = &item {
                let elsewhere = IN_RUNTIME.contains(&f.path.as_str());
                assert_eq!(blocks(&item).is_empty(), elsewhere, "{}", f.path);
            }
        }
        assert_eq!(
            blocks(&Item::ApiKey(schema::KeyCard::Brave)),
            [Block::Assistant]
        );
        assert_eq!(blocks(&Item::Providers), [Block::Assistant]);
    }

    #[test]
    fn modules_land_on_their_feature_tab() {
        let at = |path: &str| {
            let item = schema::items()
                .into_iter()
                .find(|i| matches!(i, Item::Field(f) if f.path == path))
                .unwrap_or_else(|| panic!("{path}"));
            blocks(&item).to_vec()
        };
        assert_eq!(at("runtime.ocr.enabled"), [Block::ScreenShare]);
        assert_eq!(at("runtime.stt.idle_s"), [Block::SpeechShare]);
        assert_eq!(at("runtime.wakeword.enabled"), [Block::WakeShare]);
        assert_eq!(at("runtime.embed.model"), []);
        assert_eq!(at("runtime.index.speed"), [Block::Search, Block::Photos]);
        assert_eq!(at("runtime.photos.enabled"), [Block::PhotosShare]);
        assert_eq!(at("launcher.hotkey"), [Block::Launcher]);
        assert_eq!(at("history.enabled"), [Block::Assistant]);
        assert_eq!(at("general.language"), [Block::General]);
        assert_eq!(at("assistant.speech_rate"), [Block::Tts]);
        assert_eq!(at("assistant.voice_de"), [Block::Tts]);
        assert_eq!(at("assistant.read_aloud"), [Block::Tts]);
        assert_eq!(at("assistant.providers.#.model"), [Block::Assistant]);
        assert_eq!(at("assistant.web.engine"), [Block::Assistant]);
    }

    #[test]
    fn every_share_block_says_what_it_does() {
        for lang in emberwick_core::i18n::Lang::ALL {
            let _l = emberwick_core::i18n::scoped(lang);
            for block in Block::ALL {
                assert_eq!(block.is_share(), !block.share_help().is_empty(), "{block:?}");
                if block.is_share() {
                    assert!(block.share_help().contains(RUNTIME_DISPLAY_NAME));
                }
            }
        }
    }
}
