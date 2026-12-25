//! `--install <name>`: what to download, shown on the page Models at its group with the
//! confirmation (`docs/ui-plan.md`, 7.6); the download starts only once the user confirms.
//! The name is a module (by id or name, as `--page` takes them), a model package by id, or
//! the local language model. A second start hands it to the open window like `--page`,
//! as the number of the target ([`Target::code`]).

use emberwick_models::groups;
use emberwick_models::modules::MODULES;
use emberwick_models::{PACKAGES, Package};

use crate::pages;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// What a module needs with the current settings.
    Module(&'static str),
    /// One package and its requirements.
    Package(&'static str),
    /// Phi-4-mini through Foundry Local.
    Llm,
}

impl Target {
    pub fn parse(name: &str) -> Option<Target> {
        let key = pages::key(name.trim());
        if matches!(
            key.as_str(),
            "llm"
                | "foundry"
                | "foundry-local"
                | "phi-4-mini"
                | "sprachmodell"
                | "lokales-sprachmodell"
                | "language-model"
                | "local-language-model"
        ) {
            return Some(Target::Llm);
        }
        // A module before a package of the same id ("ocr", "photos", "wakeword"): installing
        // the module fetches that package and what it needs besides.
        if let Some(m) = MODULES
            .iter()
            .find(|m| [m.id, m.name_de, m.name_en].iter().any(|n| pages::key(n) == key))
        {
            // Note search has no model of its own; it searches by meaning with the embeddings.
            let id = if m.packages.is_empty() { "embed" } else { m.id };
            return Some(Target::Module(id));
        }
        Package::by_id(&key).map(|p| Target::Package(p.id))
    }

    /// The group on the page Models.
    pub fn group(self) -> &'static str {
        match self {
            Target::Module(id) => id,
            Target::Package(id) => Package::by_id(id)
                .and_then(groups::owner)
                .map_or("", |m| m.id),
            Target::Llm => "llm",
        }
    }

    /// Its number, for a running window.
    pub fn code(self) -> i32 {
        all().iter().position(|t| *t == self).map_or(-1, |i| i as i32)
    }

    pub fn from_code(code: i32) -> Option<Target> {
        usize::try_from(code).ok().and_then(|i| all().get(i).copied())
    }
}

/// Every target in a fixed order: the numbers stay the same between two starts of the
/// same version.
fn all() -> Vec<Target> {
    groups::ORDER
        .iter()
        .map(|id| Target::Module(id))
        .chain(PACKAGES.iter().map(|p| Target::Package(p.id)))
        .chain(std::iter::once(Target::Llm))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modules_packages_and_the_language_model_are_named_like_pages() {
        assert_eq!(Target::parse("wakeword"), Some(Target::Module("wakeword")));
        assert_eq!(Target::parse("Weckwort"), Some(Target::Module("wakeword")));
        assert_eq!(Target::parse("speech output"), Some(Target::Module("tts")));
        assert_eq!(Target::parse("Sprachausgabe"), Some(Target::Module("tts")));
        assert_eq!(Target::parse("einbettungen"), Some(Target::Module("embed")));
        assert_eq!(Target::parse("notizsuche"), Some(Target::Module("embed")));
        assert_eq!(Target::parse("vad"), Some(Target::Package("vad")));
        assert_eq!(Target::parse("tts-pocket-en"), Some(Target::Package("tts-pocket-en")));
        assert_eq!(Target::parse("Foundry"), Some(Target::Llm));
        assert_eq!(Target::parse("lokales Sprachmodell"), Some(Target::Llm));
        assert_eq!(Target::parse("nichts"), None);
        assert_eq!(Target::parse(""), None);
    }

    #[test]
    fn every_target_has_a_group_and_survives_the_hand_over() {
        for t in all() {
            let group = t.group();
            assert!(group == "llm" || groups::ORDER.contains(&group), "{t:?}");
            assert_eq!(Target::from_code(t.code()), Some(t));
        }
        assert_eq!(Target::Package("vad").group(), "stt");
        assert_eq!(Target::Package("tts-pocket-mimi").group(), "tts");
        assert_eq!(Target::from_code(-1), None);
        assert_eq!(Target::from_code(10_000), None);
    }
}
