//! Modules of the local AI runtime: each one a service with its own lifecycle.
//!
//! A module is *installed* when the model packages it needs with the current
//! settings are complete, *enabled* by its switch in `[runtime.<id>]`, and
//! *loaded* while the runtime holds its model in memory. Disabling keeps models
//! and data; uninstalling removes everything a module owns: its [`Module::packages`]
//! and its [`Module::data`] folders, never the packages it only [`Module::uses`]. Apps (screen search, the assistant,
//! third-party tools) can name the modules they need by [`Module::id`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use emberwick_core::config::{Config, EmbedModelKind, SpeechEngineKind};
use emberwick_core::tr;

use crate::{Package, State};

pub struct Module {
    /// Stable id, also the config table (`[runtime.<id>]`) and the method prefix.
    pub id: &'static str,
    pub name_de: &'static str,
    pub name_en: &'static str,
    pub description_de: &'static str,
    pub description_en: &'static str,
    /// Runtime methods and notifications it provides.
    pub methods: &'static [&'static str],
    pub notifications: &'static [&'static str],
    /// Every model package that belongs to it (all are removed on uninstall,
    /// including alternatives not in use).
    pub packages: &'static [&'static str],
    /// Packages of other modules it needs as well (the wake word uses the voice activity
    /// detector of speech recognition). Installing downloads them; uninstalling leaves
    /// them to their owner.
    pub uses: &'static [&'static str],
    /// The packages it needs with these settings, from `packages` and `uses`.
    pub required: fn(&Config) -> Vec<&'static str>,
    /// Packages it works without but uses when they are there, with these settings (the
    /// local voices of speech output, per chosen language; without them Windows speaks).
    pub optional: fn(&Config) -> Vec<&'static str>,
    /// Folders below the app data folder that belong to it (removed on uninstall).
    pub data: &'static [&'static str],
    /// Who may use it: every program, or only those the user approved (folders, wake words).
    pub access: Access,
    enabled: fn(&Config) -> bool,
    idle_s: fn(&Config) -> u32,
    pub default_idle_s: u32,
}

/// Who may use a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Every program of the user's account: the module only processes what the
    /// program sends itself.
    Open,
    /// Only programs the user approved: the module reads the user's folders or listens to
    /// the microphone.
    Consent,
}

impl Access {
    /// "Alle Programme" or "Nur mit Freigabe · 2 Programme", `programs` being those approved
    /// (`None` while unknown).
    pub fn label(self, programs: Option<usize>) -> String {
        match (self, programs) {
            (Access::Open, _) => tr!("Alle Programme", "All programs").to_string(),
            (Access::Consent, None) => tr!("Nur mit Freigabe", "Approved programs only").to_string(),
            (Access::Consent, Some(1)) => tr!(
                "Nur mit Freigabe · 1 Programm",
                "Approved programs only · 1"
            )
            .to_string(),
            (Access::Consent, Some(n)) => tr!(
                "Nur mit Freigabe · {n} Programme",
                "Approved programs only · {n}",
                n = n
            ),
        }
    }

    /// Why it is so, under the label.
    pub fn help(self) -> String {
        match self {
            Access::Open => tr!(
                "Jedes Programm deines Windows-Kontos kann es nutzen, solange es eingeschaltet ist. Es verarbeitet nur, was das Programm selbst mitschickt; deshalb fragt {runtime} nicht nach.",
                "Any program in your Windows account can use it while it's on. It only processes what the program sends, so {runtime} doesn't ask.",
                runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
            ),
            Access::Consent => tr!(
                "Ein Programm fragt dich, bevor es einen Ordner oder ein Weckwort bekommt. Ändern unter „Programme“.",
                "A program asks you before it gets a folder or a wake word. Change this under Programs."
            )
            .to_string(),
        }
    }
}

pub static MODULES: &[Module] = &[
    Module {
        id: "ocr",
        name_de: "Texterkennung",
        name_en: "Text recognition",
        description_de: "Liest Text aus Bildern (PaddleOCR PP-OCRv5), mit Zeilen, Wörtern und Positionen.",
        description_en: "Reads text from images (PaddleOCR PP-OCRv5), with lines, words and positions.",
        methods: &["ocr.recognize"],
        notifications: &[],
        packages: &["ocr"],
        uses: &[],
        required: |_| vec!["ocr"],
        optional: |_| Vec::new(),
        data: &["modules/ocr"],
        access: Access::Open,
        enabled: |c| c.runtime.ocr.enabled,
        idle_s: |c| c.runtime.ocr.idle_s,
        default_idle_s: 60,
    },
    Module {
        id: "stt",
        name_de: "Spracherkennung",
        name_en: "Speech recognition",
        description_de: "Macht aus Aufnahmen Text (Parakeet oder Whisper, Silero VAD), mit Zeitmarken.",
        description_en: "Turns recordings into text (Parakeet or Whisper, Silero VAD), with timestamps.",
        methods: &["stt.transcribe"],
        notifications: &["stt.segment"],
        packages: &["vad", "parakeet", "whisper"],
        uses: &[],
        required: |c| match c.speech.engine {
            SpeechEngineKind::Parakeet => vec!["vad", "parakeet"],
            SpeechEngineKind::Whisper => vec!["vad", "whisper"],
        },
        optional: |_| Vec::new(),
        data: &["modules/stt"],
        access: Access::Open,
        enabled: |c| c.runtime.stt.enabled,
        idle_s: |c| c.runtime.stt.idle_s,
        default_idle_s: 120,
    },
    Module {
        id: "embed",
        name_de: "Einbettungen",
        name_en: "Embeddings",
        description_de: "Wandelt Texte in Vektoren um, mit denen Programme nach Bedeutung suchen (EmbeddingGemma oder multilingual-e5).",
        description_en: "Turns texts into vectors that programs use to search by meaning (EmbeddingGemma or multilingual-e5).",
        methods: &["embed.texts"],
        notifications: &[],
        packages: &["embed-gemma", "embed-e5"],
        uses: &[],
        required: |c| match c.runtime.embed.model {
            EmbedModelKind::Gemma => vec!["embed-gemma"],
            EmbedModelKind::E5 => vec!["embed-e5"],
        },
        optional: |_| Vec::new(),
        data: &["modules/embed"],
        access: Access::Open,
        enabled: |c| c.runtime.embed.enabled,
        idle_s: |c| c.runtime.embed.idle_s,
        default_idle_s: 180,
    },
    // Owns no model: keyword search works without one, searching by meaning uses the
    // `embed` module. Its data folder holds the databases and the folder approvals.
    Module {
        id: "index",
        name_de: "Notizsuche",
        name_en: "Note search",
        description_de: "Durchsucht Ordner mit Notizen, die du einem Programm freigibst, nach Bedeutung oder Stichwort; hält den Index im Hintergrund aktuell.",
        description_en: "Searches folders of notes you share with a program by meaning or keyword; keeps the index up to date in the background.",
        methods: &[
            "index.add_folder",
            "index.remove",
            "index.list",
            "index.status",
            "index.sync",
            "index.search",
        ],
        notifications: &["index.progress"],
        packages: &[],
        uses: &[],
        required: |_| Vec::new(),
        optional: |_| Vec::new(),
        data: &["index"],
        access: Access::Consent,
        enabled: |c| c.runtime.index.enabled,
        idle_s: |c| c.runtime.index.idle_s,
        default_idle_s: 300,
    },
    // Photos share the index module's folders, databases and sync; this module owns the
    // model that sees them (SigLIP 2) and the photo-only methods. Its data folder holds
    // the tag vectors, computed once from the vocabulary.
    Module {
        id: "photos",
        name_de: "Fotosuche",
        name_en: "Photo search",
        description_de: "Findet Fotos in freigegebenen Ordnern nach ihrem Inhalt, vergibt Schlagwörter und findet ähnliche Fotos (SigLIP 2).",
        description_en: "Finds photos in shared folders by what they show, tags them and finds similar photos (SigLIP 2).",
        methods: &["photos.similar", "photos.tags"],
        notifications: &[],
        packages: &["photos"],
        uses: &[],
        required: |_| vec!["photos"],
        optional: |_| Vec::new(),
        data: &["modules/photos"],
        access: Access::Consent,
        enabled: |c| c.runtime.photos.enabled,
        idle_s: |c| c.runtime.photos.idle_s,
        default_idle_s: 180,
    },
    Module {
        id: "tts",
        name_de: "Sprachausgabe",
        name_en: "Speech output",
        description_de: "Liest Text und Markdown vor, auch während der Text noch entsteht: mit eigenen Stimmen (Pocket TTS), die Sprache Satz für Satz erkannt, sonst mit denen von Windows.",
        description_en: "Reads text and Markdown aloud, even while the text is still being written: with its own voices (Pocket TTS), the language detected sentence by sentence, otherwise with the Windows voices.",
        methods: &[
            "tts.voices",
            "tts.speak",
            "tts.append",
            "tts.stop",
            "tts.pause",
            "tts.resume",
        ],
        notifications: &["tts.segment", "tts.done"],
        // Windows always has voices, so nothing is required; the local voices are optional,
        // one package per chosen language plus the decoder they share.
        packages: &["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"],
        uses: &[],
        required: |_| Vec::new(),
        optional: |c| {
            let mut ids: Vec<&'static str> = crate::TTS_LANGUAGES
                .iter()
                .filter(|l| c.runtime.speaks(l))
                .filter_map(|l| crate::tts_package(l))
                .map(|p| p.id)
                .collect();
            if !ids.is_empty() {
                ids.insert(0, "tts-pocket-mimi");
            }
            ids
        },
        data: &[],
        access: Access::Open,
        enabled: |c| c.runtime.tts.enabled,
        idle_s: |c| c.runtime.tts.idle_s,
        default_idle_s: 30,
    },
    // Listens only while a program is subscribed; the models stay loaded for that time
    // and go after the idle period once the last subscription ends.
    Module {
        id: "wakeword",
        name_de: "Weckwort",
        name_en: "Wake word",
        description_de: "Hört auf deine Weckwörter, die du je dreimal aufnimmst, und meldet sie den Programmen, denen du sie freigibst. Speichert keine Aufnahmen.",
        description_en: "Listens for your wake words, each recorded three times, and tells the programs you share them with. Stores no recordings.",
        methods: &[
            "wakeword.check",
            "wakeword.add_samples",
            "wakeword.phrases",
            "wakeword.update",
            "wakeword.delete",
            "wakeword.request",
            "wakeword.subscribe",
            "wakeword.unsubscribe",
            "wakeword.pause",
            "wakeword.resume",
            "wakeword.take_audio",
            "wakeword.feedback",
            "wakeword.stats",
        ],
        notifications: &["wakeword.detected", "wakeword.score", "wakeword.state"],
        packages: &["wakeword"],
        uses: &["vad"],
        required: |_| vec!["wakeword", "vad"],
        optional: |_| Vec::new(),
        data: &["modules/wakeword"],
        access: Access::Consent,
        enabled: |c| c.runtime.wakeword.enabled,
        idle_s: |c| c.runtime.wakeword.idle_s,
        default_idle_s: 30,
    },
    // Foundry Local serves the model and holds it, not the runtime: it needs no package
    // of the runtime, `llm.endpoint` names what is missing (Foundry or the model, both
    // downloaded on the page Models), and Foundry stops itself after the idle time.
    // Open like Foundry itself, which answers every program on this computer.
    Module {
        id: "llm",
        name_de: "Sprachmodell",
        name_en: "Language model",
        description_de: "Beantwortet Fragen und schreibt Texte mit Phi-4-mini auf diesem Gerät, über Foundry Local (OpenAI-kompatibel). Die Laufzeit startet es für jedes Programm.",
        description_en: "Answers questions and writes text with Phi-4-mini on this device, through Foundry Local (OpenAI-compatible). The runtime starts it for every program.",
        methods: &["llm.endpoint"],
        notifications: &["llm.progress"],
        packages: &[],
        uses: &[],
        required: |_| Vec::new(),
        optional: |_| Vec::new(),
        data: &[],
        access: Access::Open,
        enabled: |c| c.runtime.llm.enabled,
        idle_s: |c| c.runtime.llm.idle_s,
        default_idle_s: 600,
    },
];

/// Shortest idle time before a model is dropped; shorter values would reload
/// it between the requests of one task.
pub const MIN_IDLE_S: u32 = 5;

impl Module {
    pub fn by_id(id: &str) -> Option<&'static Module> {
        MODULES.iter().find(|m| m.id == id)
    }

    /// Name in the UI language.
    pub fn name(&self) -> &'static str {
        emberwick_core::i18n::Text::new(self.name_de, self.name_en).get()
    }

    /// Description in the UI language.
    pub fn description(&self) -> &'static str {
        emberwick_core::i18n::Text::new(self.description_de, self.description_en).get()
    }

    /// The label of every module's switch, in the app and in the runtime manager alike.
    pub fn switch_label() -> &'static str {
        tr!("Modul eingeschaltet", "Module on")
    }

    /// What turning the module off means, under its switch. The same for every program:
    /// the own apps follow the switch too, also where they load the models themselves (B9).
    pub fn switch_help(&self) -> String {
        let app = emberwick_core::app::DISPLAY_NAME;
        match self.id {
            // The assistant falls back to the Windows voices in its own process.
            "tts" => tr!(
                "Aus: Kein Programm kann das Modul nutzen, auch {app} nicht; der {assistant} liest dann mit den Stimmen von Windows vor. Modelle und Daten bleiben.",
                "Off: no program can use the module, {app} included; the {assistant} then reads aloud with the Windows voices. Models and data stay.",
                app = app,
                assistant = emberwick_core::app::ASSISTANT.get()
            ),
            // Foundry answers on its own port whatever the switch says; the runtime only
            // stops starting it.
            "llm" => tr!(
                "Aus: {runtime} startet das Sprachmodell für kein Programm mehr, auch für {app} nicht. Foundry Local und das Modell bleiben installiert.",
                "Off: {runtime} no longer starts the language model for any program, {app} included. Foundry Local and the model stay installed.",
                runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME,
                app = app
            ),
            _ => tr!(
                "Aus: Kein Programm kann das Modul nutzen, auch {app} nicht. Modelle und Daten bleiben.",
                "Off: no program can use the module, {app} included. Models and data stay.",
                app = app
            ),
        }
    }

    pub fn enabled(&self, cfg: &Config) -> bool {
        (self.enabled)(cfg)
    }

    /// What the own apps show where they would use the module while it is turned off
    /// (`docs/ui-plan.md`, B9); `None` while it is on. Off means off for every program,
    /// so screen search and the assistant say why instead of failing silently.
    pub fn off_hint(&self, cfg: &Config) -> Option<OffHint> {
        (!self.enabled(cfg)).then(|| OffHint {
            module: self.id,
            text: tr!(
                "{module} ist in {runtime} ausgeschaltet",
                "{module} is turned off in {runtime}",
                module = self.name(),
                runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
            ),
        })
    }

    /// How long the runtime keeps the model without requests.
    pub fn idle_unload(&self, cfg: &Config) -> Duration {
        Duration::from_secs((self.idle_s)(cfg).clamp(MIN_IDLE_S, 86_400) as u64)
    }

    /// Required packages that are not complete in `models_dir`, with what is
    /// wrong with each. Empty means installed.
    pub fn missing(&self, cfg: &Config, models_dir: &Path) -> Vec<(&'static Package, Vec<String>)> {
        (self.required)(cfg)
            .into_iter()
            .filter_map(Package::by_id)
            .filter_map(|p| {
                let scan = p.scan(models_dir);
                (scan.state != State::Complete).then_some((p, scan.problems))
            })
            .collect()
    }

    pub fn installed(&self, cfg: &Config, models_dir: &Path) -> bool {
        self.missing(cfg, models_dir).is_empty()
    }

    /// Optional packages for these settings that are not complete in `models_dir`.
    pub fn offered(&self, cfg: &Config, models_dir: &Path) -> Vec<&'static Package> {
        (self.optional)(cfg)
            .into_iter()
            .filter_map(Package::by_id)
            .filter(|p| p.scan(models_dir).state != State::Complete)
            .collect()
    }

    /// The data folders it owns, below `data_dir`.
    pub fn data_dirs(&self, data_dir: &Path) -> Vec<PathBuf> {
        self.data
            .iter()
            .map(|d| data_dir.join(d.replace('/', "\\")))
            .collect()
    }

    /// Its symbol (Segoe Fluent Icons), the same in the app and in the runtime manager.
    pub fn glyph(&self) -> &'static str {
        match self.id {
            "ocr" => "\u{E8D2}",
            "stt" => "\u{E720}",
            "embed" => "\u{E8F1}",
            "tts" => "\u{E767}",
            "wakeword" => "\u{EA8F}",
            "photos" => "\u{E91B}",
            "llm" => "\u{E99A}",
            _ => "\u{E721}",
        }
    }
}

/// A module that is turned off, where an own app would use it: "Texterkennung ist in
/// Emberwick Runtime ausgeschaltet", with a button to the module's page there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffHint {
    /// The module's id, which is also its page in the runtime manager.
    pub module: &'static str,
    pub text: String,
}

impl OffHint {
    /// The label of the button.
    pub fn action() -> &'static str {
        tr!("Öffnen", "Open")
    }
}

/// Arguments for the runtime manager that open the page of module `id`, where its switch is.
pub fn manager_page(id: &str) -> String {
    format!("{} {id}", emberwick_core::app::ARG_PAGE)
}

/// [`Module::off_hint`] of module `id`; `None` for an unknown id.
pub fn off_hint(cfg: &Config, id: &str) -> Option<OffHint> {
    Module::by_id(id)?.off_hint(cfg)
}

/// Why the wake word is paused, from `wakeword.state` (`docs/runtime-api.md`), as the app
/// and the runtime manager say it.
pub fn pause_reason(reason: &str) -> &'static str {
    match reason {
        "locked" => tr!("Bildschirm gesperrt", "Screen locked"),
        "screen_off" => tr!("Bildschirm aus", "Screen off"),
        "microphone_busy" => tr!(
            "Mikrofon wird von einem anderen Programm genutzt",
            "Microphone in use by another program"
        ),
        "battery" => tr!("Akkubetrieb", "On battery"),
        _ => tr!("Von einem Programm angehalten", "Paused by a program"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_reads_the_users_data_needs_an_approval() {
        let consent: Vec<&str> = MODULES
            .iter()
            .filter(|m| m.access == Access::Consent)
            .map(|m| m.id)
            .collect();
        assert_eq!(consent, ["index", "photos", "wakeword"]);
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(Access::Consent.label(Some(1)), "Nur mit Freigabe · 1 Programm");
        assert_eq!(Access::Consent.label(Some(2)), "Nur mit Freigabe · 2 Programme");
        assert_eq!(Access::Consent.label(None), "Nur mit Freigabe");
        assert!(Access::Open.help().contains(emberwick_core::app::RUNTIME_DISPLAY_NAME));
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert_eq!(Access::Open.label(Some(3)), "All programs");
        assert_eq!(Access::Consent.label(Some(0)), "Approved programs only · 0");
    }

    #[test]
    fn every_switch_says_what_off_means() {
        for lang in emberwick_core::i18n::Lang::ALL {
            let _l = emberwick_core::i18n::scoped(lang);
            assert!(!Module::switch_label().is_empty());
            for m in MODULES {
                let help = m.switch_help();
                // Off is off for every program, the own apps included (Q4).
                assert!(help.contains(emberwick_core::app::DISPLAY_NAME), "{}: {help}", m.id);
                // Only speech output says what the assistant does without it.
                assert_eq!(
                    help.contains(emberwick_core::app::ASSISTANT.get()),
                    m.id == "tts",
                    "{}: {help}",
                    m.id
                );
            }
        }
        // Text and speech recognition say the same as every other module.
        let app = emberwick_core::app::DISPLAY_NAME;
        for (lang, standard) in [
            (
                emberwick_core::i18n::Lang::De,
                format!("Aus: Kein Programm kann das Modul nutzen, auch {app} nicht. Modelle und Daten bleiben."),
            ),
            (
                emberwick_core::i18n::Lang::En,
                format!("Off: no program can use the module, {app} included. Models and data stay."),
            ),
        ] {
            let _l = emberwick_core::i18n::scoped(lang);
            for id in ["ocr", "stt", "embed"] {
                assert_eq!(Module::by_id(id).unwrap().switch_help(), standard, "{id}");
            }
        }
    }

    #[test]
    fn a_module_that_is_off_says_where_to_turn_it_on() {
        use emberwick_core::app::RUNTIME_DISPLAY_NAME;
        use emberwick_core::i18n::{Lang, scoped};
        let mut cfg = Config::default();
        for m in MODULES {
            assert_eq!(m.off_hint(&cfg), None, "{} is on by default", m.id);
        }
        cfg.runtime.ocr.enabled = false;
        cfg.runtime.stt.enabled = false;
        assert_eq!(off_hint(&cfg, "embed"), None, "only the module that is off");
        assert_eq!(off_hint(&cfg, "nonsense"), None);
        let _l = scoped(Lang::De);
        let ocr = off_hint(&cfg, "ocr").unwrap();
        assert_eq!(ocr.text, format!("Texterkennung ist in {RUNTIME_DISPLAY_NAME} ausgeschaltet"));
        assert_eq!(manager_page(ocr.module), "--page ocr");
        assert_eq!(OffHint::action(), "Öffnen");
        let stt = off_hint(&cfg, "stt").unwrap();
        assert_eq!(stt.text, format!("Spracherkennung ist in {RUNTIME_DISPLAY_NAME} ausgeschaltet"));
        assert_eq!(manager_page(stt.module), "--page stt");
        let _l = scoped(Lang::En);
        assert_eq!(
            off_hint(&cfg, "ocr").unwrap().text,
            format!("Text recognition is turned off in {RUNTIME_DISPLAY_NAME}")
        );
        assert_eq!(
            off_hint(&cfg, "stt").unwrap().text,
            format!("Speech recognition is turned off in {RUNTIME_DISPLAY_NAME}")
        );
        assert_eq!(OffHint::action(), "Open");
    }

    #[test]
    fn manifests_are_consistent() {
        let cfg = Config::default();
        for m in MODULES {
            assert!(Module::by_id(m.id).is_some());
            for id in m.packages {
                assert!(
                    Package::by_id(id).is_some(),
                    "{}: unknown package {id}",
                    m.id
                );
            }
            for id in (m.required)(&cfg).into_iter().chain((m.optional)(&cfg)) {
                assert!(
                    m.packages.contains(&id) || m.uses.contains(&id),
                    "{}: requires {id} it neither owns nor uses",
                    m.id
                );
            }
            // What a package needs, the module needs as well, so `missing` and `installed`
            // agree with what a download fetches.
            for list in [(m.required)(&cfg), (m.optional)(&cfg)] {
                for id in &list {
                    for r in Package::by_id(id).unwrap().requirements() {
                        assert!(list.contains(&r.id), "{}: {id} needs {}", m.id, r.id);
                    }
                }
            }
            for id in m.packages {
                for r in Package::by_id(id).unwrap().requirements() {
                    assert!(
                        m.packages.contains(&r.id) || m.uses.contains(&r.id),
                        "{}: {id} needs {} it neither owns nor uses",
                        m.id,
                        r.id
                    );
                }
            }
            // A package it uses belongs to another module, which removes it.
            for id in m.uses {
                assert!(
                    MODULES
                        .iter()
                        .any(|o| o.id != m.id && o.packages.contains(id)),
                    "{}: uses {id} nobody owns",
                    m.id
                );
            }
            assert!(
                m.methods
                    .iter()
                    .all(|x| x.starts_with(&format!("{}.", m.id)))
            );
            assert_eq!(
                m.idle_unload(&cfg),
                Duration::from_secs(m.default_idle_s as u64)
            );
            assert!(m.enabled(&cfg));
        }
        // No package belongs to two modules: uninstalling one must not break another.
        let mut owned: Vec<&str> = MODULES
            .iter()
            .flat_map(|m| m.packages.iter().copied())
            .collect();
        let all = owned.len();
        owned.sort();
        owned.dedup();
        assert_eq!(owned.len(), all);
    }

    #[test]
    fn requirements_follow_the_settings() {
        let mut cfg = Config::default();
        let stt = Module::by_id("stt").unwrap();
        assert_eq!((stt.required)(&cfg), ["vad", "parakeet"]);
        cfg.speech.engine = SpeechEngineKind::Whisper;
        assert_eq!((stt.required)(&cfg), ["vad", "whisper"]);
        cfg.runtime.stt.enabled = false;
        cfg.runtime.stt.idle_s = 1;
        assert!(!stt.enabled(&cfg));
        assert_eq!(
            stt.idle_unload(&cfg),
            Duration::from_secs(MIN_IDLE_S as u64)
        );
        let embed = Module::by_id("embed").unwrap();
        assert_eq!((embed.required)(&cfg), ["embed-gemma"]);
        cfg.runtime.embed.model = EmbedModelKind::E5;
        assert_eq!((embed.required)(&cfg), ["embed-e5"]);
        let tts = Module::by_id("tts").unwrap();
        assert!((tts.required)(&cfg).is_empty(), "Windows always speaks");
        assert_eq!(
            (tts.optional)(&cfg),
            ["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"]
        );
        cfg.runtime.languages = vec!["en".into(), "fr".into()];
        assert_eq!((tts.optional)(&cfg), ["tts-pocket-mimi", "tts-pocket-en"]);
        cfg.runtime.languages.clear();
        assert!((tts.optional)(&cfg).is_empty());
    }

    #[test]
    fn an_empty_models_folder_installs_nothing() {
        let tmp = emberwick_core::files::TestDir::new("modules-empty");
        let dir = tmp.join("models");
        let cfg = Config::default();
        for m in MODULES {
            // A module without models (the index, speech output) is always installed.
            assert_eq!(m.installed(&cfg, &dir), (m.required)(&cfg).is_empty(), "{}", m.id);
            assert_eq!(m.missing(&cfg, &dir).len(), (m.required)(&cfg).len());
        }
    }
}
