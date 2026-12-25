//! What a package row says: whether the settings need the package, crossed with what is
//! on the disk (`docs/ui-plan.md`, 7.2). The app and the runtime manager both show it, so
//! "needed" means the same in both: an enabled module asks for the package, or the own
//! apps load it themselves ([`Module::in_process`]). A module that is off needs nothing,
//! so it never asks for a download.

use emberwick_core::config::Config;
use emberwick_core::tr;

use crate::modules::{MODULES, Module};
use crate::{Package, State};

/// Need × presence of one package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Needed and complete.
    InUse,
    /// Needed, but nothing of it is on the disk.
    Needed,
    /// Some files are missing or have the wrong size.
    Incomplete { needed: bool },
    /// Complete, but nothing needs it with these settings.
    Unused,
    /// Neither needed nor there.
    NotInstalled,
}

/// How a state reads: the tones of `Badge` and `InfoBar` in `crates/fluent/ui/widgets.slint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Success,
    Caution,
    Critical,
    Info,
}

impl Standing {
    pub fn of(needed: bool, state: State) -> Standing {
        match (needed, state) {
            (true, State::Complete) => Standing::InUse,
            (true, State::Missing) => Standing::Needed,
            (needed, State::Incomplete) => Standing::Incomplete { needed },
            (false, State::Complete) => Standing::Unused,
            (false, State::Missing) => Standing::NotInstalled,
        }
    }

    /// "In Verwendung", "Gebraucht für Spracherkennung" …; `purpose` names who needs it.
    pub fn label(self, purpose: &str) -> String {
        match self {
            Standing::InUse => tr!("In Verwendung", "In use").into(),
            Standing::Needed => tr!(
                "Gebraucht für {purpose}",
                "Needed for {purpose}",
                purpose = purpose
            ),
            Standing::Incomplete { .. } => tr!("Unvollständig", "Incomplete").into(),
            Standing::Unused => {
                tr!("Installiert, nicht in Verwendung", "Installed, not in use").into()
            }
            Standing::NotInstalled => tr!("Nicht installiert", "Not installed").into(),
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Standing::InUse => Tone::Success,
            Standing::Needed | Standing::Incomplete { needed: true } => Tone::Caution,
            Standing::Incomplete { needed: false } | Standing::Unused | Standing::NotInstalled => {
                Tone::Neutral
            }
        }
    }
}

/// The modules that need `p` with these settings: they ask for it and are on, or the own
/// apps load it themselves. Pass the settings as this build follows them (Whisper falls
/// back to Parakeet when it is not compiled in).
pub fn needed_by(p: &Package, cfg: &Config) -> Vec<&'static Module> {
    MODULES
        .iter()
        .filter(|m| {
            let asks = (m.required)(cfg).contains(&p.id) || (m.optional)(cfg).contains(&p.id);
            asks && (m.enabled(cfg) || (m.in_process && (p.in_use)(cfg)))
        })
        .collect()
}

/// Whether anything needs `p` with these settings.
pub fn needed(p: &Package, cfg: &Config) -> bool {
    !needed_by(p, cfg).is_empty()
}

/// Who needs `p`, for "Gebraucht für …": the modules, and the language of a voice package.
pub fn purpose(p: &Package, cfg: &Config) -> String {
    let modules: Vec<&str> = needed_by(p, cfg).iter().map(|m| m.name()).collect();
    let modules = modules.join(tr!(" und ", " and "));
    match p.languages {
        crate::Languages::Only(&[code]) if p.id.starts_with("tts-") => {
            format!("{modules} ({})", crate::language_name(code))
        }
        _ => modules,
    }
}

/// The standing of `p` in `models_dir` with these settings, with its label.
pub fn standing(p: &Package, cfg: &Config, state: State) -> (Standing, String) {
    let s = Standing::of(needed(p, cfg), state);
    (s, s.label(&purpose(p, cfg)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::config::{EmbedModelKind, OcrEngineKind, SpeechEngineKind};

    fn pkg(id: &str) -> &'static Package {
        Package::by_id(id).unwrap()
    }

    #[test]
    fn need_and_presence_give_one_standing() {
        use State::*;
        assert_eq!(Standing::of(true, Complete), Standing::InUse);
        assert_eq!(Standing::of(true, Missing), Standing::Needed);
        assert_eq!(
            Standing::of(true, Incomplete),
            Standing::Incomplete { needed: true }
        );
        assert_eq!(Standing::of(false, Complete), Standing::Unused);
        assert_eq!(Standing::of(false, Missing), Standing::NotInstalled);
        assert_eq!(
            Standing::of(false, Incomplete),
            Standing::Incomplete { needed: false }
        );
        // Only what is needed and not there asks for attention.
        let tones: Vec<Tone> = [
            Standing::InUse,
            Standing::Needed,
            Standing::Incomplete { needed: true },
            Standing::Incomplete { needed: false },
            Standing::Unused,
            Standing::NotInstalled,
        ]
        .iter()
        .map(|s| s.tone())
        .collect();
        assert_eq!(
            tones,
            [
                Tone::Success,
                Tone::Caution,
                Tone::Caution,
                Tone::Neutral,
                Tone::Neutral,
                Tone::Neutral
            ]
        );
    }

    #[test]
    fn labels_exist_in_both_languages() {
        for lang in emberwick_core::i18n::Lang::ALL {
            let _l = emberwick_core::i18n::scoped(lang);
            for s in [
                Standing::InUse,
                Standing::Needed,
                Standing::Unused,
                Standing::NotInstalled,
            ] {
                assert!(!s.label("x").is_empty());
            }
        }
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let cfg = Config::default();
        assert_eq!(
            standing(pkg("tts-pocket-en"), &cfg, State::Missing).1,
            "Gebraucht für Sprachausgabe (Englisch)"
        );
        assert_eq!(
            standing(pkg("vad"), &cfg, State::Missing).1,
            "Gebraucht für Spracherkennung und Weckwort"
        );
        assert_eq!(
            standing(pkg("vad"), &cfg, State::Complete).1,
            "In Verwendung"
        );
    }

    #[test]
    fn a_module_that_is_off_needs_nothing() {
        let mut cfg = Config::default();
        // Out of the box every module is on and both languages are chosen.
        for p in [
            "ocr",
            "vad",
            "parakeet",
            "embed-gemma",
            "photos",
            "wakeword",
            "tts-pocket-mimi",
            "tts-pocket-de",
            "tts-pocket-en",
        ] {
            assert!(needed(pkg(p), &cfg), "{p}");
        }
        // Alternatives that are not chosen are not needed.
        for p in ["whisper", "embed-e5"] {
            assert!(!needed(pkg(p), &cfg), "{p}");
        }
        cfg.runtime.embed.model = EmbedModelKind::E5;
        assert!(needed(pkg("embed-e5"), &cfg) && !needed(pkg("embed-gemma"), &cfg));

        cfg.runtime.photos.enabled = false;
        cfg.runtime.wakeword.enabled = false;
        cfg.runtime.embed.enabled = false;
        cfg.runtime.tts.enabled = false;
        for p in [
            "photos",
            "wakeword",
            "embed-e5",
            "tts-pocket-mimi",
            "tts-pocket-de",
        ] {
            assert!(!needed(pkg(p), &cfg), "{p}");
        }
        // Without English the English voices are not needed, the decoder still is.
        cfg.runtime.tts.enabled = true;
        cfg.runtime.languages = vec!["de".into()];
        assert!(needed(pkg("tts-pocket-mimi"), &cfg) && needed(pkg("tts-pocket-de"), &cfg));
        assert!(!needed(pkg("tts-pocket-en"), &cfg));
    }

    #[test]
    fn the_own_apps_keep_their_models_needed() {
        let mut cfg = Config::default();
        cfg.runtime.ocr.enabled = false;
        cfg.runtime.stt.enabled = false;
        cfg.runtime.wakeword.enabled = false;
        // Screen search and dictation load these themselves.
        for p in ["ocr", "vad", "parakeet"] {
            assert!(needed(pkg(p), &cfg), "{p}");
        }
        // Unless the screen search reads with Windows' own text recognition.
        cfg.ocr.engine = OcrEngineKind::Windows;
        assert!(!needed(pkg("ocr"), &cfg));
        cfg.runtime.ocr.enabled = true;
        assert!(needed(pkg("ocr"), &cfg), "other programs use the module");
        cfg.speech.engine = SpeechEngineKind::Whisper;
        assert!(needed(pkg("whisper"), &cfg) && !needed(pkg("parakeet"), &cfg));
    }
}
