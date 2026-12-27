//! The pages of the manager window and the names `--page` takes for them.
//!
//! `ManagerState.page` in ui/state.slint holds the code: 0 the overview, 1 to 7 the
//! module pages in the order of [`MODULE_ORDER`], the local language model (listed with
//! the modules, which it becomes once the runtime serves it), then Modelle, Programme
//! and Info.

/// The modules in the order of the sidebar: what a program does with your voice and
/// text first, the searches last.
pub const MODULE_ORDER: [&str; 7] = ["ocr", "stt", "tts", "wakeword", "embed", "index", "photos"];

pub const OVERVIEW: i32 = 0;
/// Sprachmodell: Foundry Local's state, unloading it and its idle time.
pub const LLM: i32 = 8;
pub const MODELS: i32 = 9;
pub const PROGRAMS: i32 = 10;
pub const INFO: i32 = 11;

/// The page of module `id`.
pub fn module(id: &str) -> Option<i32> {
    MODULE_ORDER
        .iter()
        .position(|m| *m == id)
        .map(|i| i as i32 + 1)
}

/// The module shown on page `page`, if it is a module page.
pub fn module_at(page: i32) -> Option<&'static str> {
    usize::try_from(page - 1)
        .ok()
        .and_then(|i| MODULE_ORDER.get(i).copied())
}

/// The page `--page` names: a page, a module by id or by its German or English name,
/// and the names and numbers of the pages before the window was split into modules
/// (links in older apps and scripts keep working).
pub fn parse(name: &str) -> Option<i32> {
    let key = key(name.trim());
    let page = match key.as_str() {
        "uebersicht" | "overview" => OVERVIEW,
        "sprachmodell" | "lokales-sprachmodell" | "language-model" | "local-language-model" | "llm" => LLM,
        "modelle" | "models" => MODELS,
        "programme" | "programs" | "apps" => PROGRAMS,
        "info" | "about" => INFO,
        // Former pages.
        "0" | "module" | "modules" => OVERVIEW,
        "1" => MODELS,
        "2" | "freigaben" | "approvals" => PROGRAMS,
        "3" | "index" => module("index")?,
        "4" => module("wakeword")?,
        _ => {
            return emberwick_models::modules::MODULES
                .iter()
                .find(|m| {
                    [m.id, m.name_de, m.name_en]
                        .iter()
                        .any(|n| self::key(n) == key)
                })
                .and_then(|m| module(m.id));
        }
    };
    Some(page)
}

/// Lower case without umlauts and spaces: `Übersicht`, `uebersicht` and `Note search` match.
pub(crate) fn key(name: &str) -> String {
    name.to_lowercase()
        .replace('ä', "ae")
        .replace('ö', "oe")
        .replace('ü', "ue")
        .replace([' ', '_'], "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_module_has_a_page() {
        // The language model has a page of its own, after the others (its download stays
        // on Models, its state is Foundry's).
        for m in emberwick_models::modules::MODULES.iter().filter(|m| m.id != "llm") {
            let page = module(m.id).unwrap_or_else(|| panic!("{} has no page", m.id));
            assert_eq!(module_at(page), Some(m.id));
            assert!(page > OVERVIEW && page < LLM);
        }
        assert_eq!(parse("llm"), Some(LLM));
        const { assert!(LLM < MODELS, "listed with the modules") };
        assert_eq!(MODULE_ORDER.len() + 1, emberwick_models::modules::MODULES.len());
        assert_eq!(module_at(OVERVIEW), None);
        assert_eq!(module_at(MODELS), None);
    }

    #[test]
    fn the_old_page_names_still_work() {
        // `apps/emberwick-app` opens `--page weckwort`; scripts may use the others.
        assert_eq!(parse("module"), Some(OVERVIEW));
        assert_eq!(parse("modelle"), Some(MODELS));
        assert_eq!(parse("freigaben"), Some(PROGRAMS));
        assert_eq!(parse("index"), module("index"));
        assert_eq!(parse("weckwort"), module("wakeword"));
        assert_eq!(parse("wakeword"), module("wakeword"));
        for (old, new) in [("0", OVERVIEW), ("1", MODELS), ("2", PROGRAMS)] {
            assert_eq!(parse(old), Some(new));
        }
        assert_eq!(parse("3"), module("index"));
        assert_eq!(parse("4"), module("wakeword"));
    }

    #[test]
    fn pages_go_by_their_names_in_both_languages() {
        assert_eq!(parse("Übersicht"), Some(OVERVIEW));
        assert_eq!(parse("uebersicht"), Some(OVERVIEW));
        assert_eq!(parse("overview"), Some(OVERVIEW));
        assert_eq!(parse("Programme"), Some(PROGRAMS));
        assert_eq!(parse("info"), Some(INFO));
        assert_eq!(parse("Sprachmodell"), Some(LLM));
        assert_eq!(parse("Language model"), Some(LLM));
        assert_eq!(parse("llm"), Some(LLM));
        assert_eq!(parse("notizsuche"), module("index"));
        assert_eq!(parse("Note search"), module("index"));
        assert_eq!(parse("fotosuche"), module("photos"));
        assert_eq!(parse("sprachausgabe"), module("tts"));
        assert_eq!(parse("speech-output"), module("tts"));
        assert_eq!(parse("ocr"), module("ocr"));
        assert_eq!(parse("nichts"), None);
    }
}
