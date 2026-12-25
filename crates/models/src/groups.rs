//! The page Models of the runtime manager (`docs/ui-plan.md`, 7.1–7.3): the packages grouped
//! by the module that owns them, each with need × presence, and what a download fetches and a
//! removal takes away once requirements are counted in.
//!
//! A requirement that exists only for packages of its own module (the audio decoder of the
//! voices) gets no row: its dependents name it in their size and details. One that other
//! modules need as well (Silero VAD of speech recognition, used by the wake word) keeps its
//! row with its owner, and the other groups only refer to it.

use emberwick_core::config::Config;
use emberwick_core::i18n::Text;
use emberwick_core::tr;

use crate::modules::{MODULES, Module};
use crate::need::{self, Standing, Tone};
use crate::{Languages, Package, Scan, State, download_plan, human_size, language_name};

/// The modules with a group, in the order of the page: that of the manager's sidebar,
/// without note search, which has no model of its own.
pub const ORDER: &[&str] = &["ocr", "stt", "tts", "wakeword", "embed", "photos"];

/// What is on the disk: the manager's scans of one pass, a models folder, or a test's table.
pub trait Disk {
    fn scan(&self, p: &'static Package) -> Scan;

    fn on_disk(&self, p: &'static Package) -> bool {
        self.scan(p).state != State::Missing
    }
}

impl Disk for std::path::PathBuf {
    fn scan(&self, p: &'static Package) -> Scan {
        p.scan(self)
    }
}

/// The name in its group: the group already says what it is for, so "Spracherkennung:
/// Silero VAD" becomes "Sprachpausen (Silero VAD)".
pub fn short_name(p: &Package) -> &'static str {
    let text = match p.id {
        "ocr" => Text::new("PP-OCRv5 mobile (lateinisch)", "PP-OCRv5 mobile (Latin)"),
        "vad" => Text::new("Sprachpausen (Silero VAD)", "Speech pauses (Silero VAD)"),
        "parakeet" => Text::new("Parakeet TDT 0.6B v3", "Parakeet TDT 0.6B v3"),
        "whisper" => Text::new("Whisper small", "Whisper small"),
        "embed-gemma" => Text::new("EmbeddingGemma 300M", "EmbeddingGemma 300M"),
        "embed-e5" => Text::new("multilingual-e5-small", "multilingual-e5-small"),
        "wakeword" => Text::new("Merkmale (openWakeWord)", "Features (openWakeWord)"),
        "photos" => Text::new("SigLIP 2 B/16", "SigLIP 2 B/16"),
        "tts-pocket-mimi" => Text::new("Audio-Decoder (Pocket TTS)", "Audio decoder (Pocket TTS)"),
        "tts-pocket-de" => Text::new("Eigene Stimmen Deutsch", "Own voices, German"),
        "tts-pocket-en" => Text::new("Eigene Stimmen Englisch", "Own voices, English"),
        _ => {
            let full = p.name.get();
            return full.split_once(": ").map_or(full, |(_, n)| n);
        }
    };
    text.get()
}

/// The module whose group shows `p`.
pub fn owner(p: &Package) -> Option<&'static Module> {
    MODULES.iter().find(|m| m.packages.contains(&p.id))
}

/// Whether `p` exists only for other packages of its own module (the audio decoder of the
/// voices): it has no row of its own while one of them is on disk.
pub fn part_of_others(p: &Package) -> bool {
    let by = p.required_by();
    let own = owner(p).map(|m| m.id);
    !by.is_empty() && by.iter().all(|d| owner(d).map(|m| m.id) == own)
}

/// The other modules whose packages need `p` ("auch fürs Weckwort").
pub fn also_for(p: &Package) -> Vec<&'static Module> {
    let own = owner(p).map(|m| m.id);
    let mut out: Vec<&'static Module> = Vec::new();
    for m in p.required_by().iter().filter_map(|d| owner(d)) {
        if Some(m.id) != own && !out.iter().any(|o| o.id == m.id) {
            out.push(m);
        }
    }
    out
}

/// Packages of other modules that the module's packages need: its group names them and
/// leaves their row to their owner (the wake word and Silero VAD).
pub fn borrowed(m: &Module) -> Vec<&'static Package> {
    let mut out: Vec<&'static Package> = Vec::new();
    let needs = m
        .packages
        .iter()
        .filter_map(|id| Package::by_id(id))
        .flat_map(|p| p.requirements())
        .chain(m.uses.iter().filter_map(|id| Package::by_id(id)));
    for r in needs {
        if !m.packages.contains(&r.id) && !out.iter().any(|o| o.id == r.id) {
            out.push(r);
        }
    }
    out
}

/// One package as its group shows it.
#[derive(Clone)]
pub struct Row {
    pub package: &'static Package,
    /// With its requirements: complete only when they are, missing when nothing of its own
    /// is there.
    pub state: State,
    pub standing: Standing,
    /// "In Verwendung", "Gebraucht für Sprachausgabe (Englisch)" …
    pub label: String,
    /// Missing or incomplete: what a download fetches. Complete: what it takes on the disk,
    /// with the requirements that would go with it.
    pub size: u64,
    /// The requirements counted in `size`.
    pub with: Vec<&'static Package>,
    /// What "Entfernen" deletes: it and the requirements of its own group that nothing else
    /// on disk needs ([`crate::removal_plan`]). Empty while nothing of it is on the disk.
    pub removal: Vec<&'static Package>,
    /// Packages on disk that need it: removing it alone would break them.
    pub dependents: Vec<&'static Package>,
    /// Files that are missing or have the wrong size, its requirements' included.
    pub problems: Vec<String>,
}

impl Row {
    /// "155 MB inkl. Audio-Decoder (Pocket TTS)"; for an incomplete package what is still
    /// missing, because its size alone would read as the size of the whole package.
    pub fn size_text(&self) -> String {
        let size = human_size(self.size);
        let names: Vec<&str> = self.with.iter().map(|p| short_name(p)).collect();
        let names = names.join(", ");
        match (self.state == State::Incomplete, names.is_empty()) {
            (false, true) => size,
            (false, false) => tr!(
                "{size} inkl. {names}",
                "{size} incl. {names}",
                size = size,
                names = names
            ),
            (true, true) => tr!("Es fehlen {size}", "{size} missing", size = size),
            (true, false) => tr!(
                "Es fehlen {size}, darunter {names}",
                "{size} missing, including {names}",
                size = size,
                names = names
            ),
        }
    }

    /// Whether "Entfernen" belongs in the row: nothing needs it, or it is one of the
    /// optional voices. A needed package can still be removed from its details.
    pub fn removable_in_row(&self) -> bool {
        !self.removal.is_empty()
            && self.dependents.is_empty()
            && (!matches!(
                self.standing,
                Standing::InUse | Standing::Incomplete { needed: true }
            ) || self.package.id.starts_with("tts-"))
    }
}

/// `p` with its requirements counted: [`Package::scan_with_requirements`] on `disk`.
pub fn scan_with_requirements(p: &'static Package, disk: &dyn Disk) -> Scan {
    let mut scan = disk.scan(p);
    if scan.state == State::Missing {
        return scan;
    }
    for r in p.requirements() {
        let req = disk.scan(r);
        if req.state != State::Complete {
            scan.state = State::Incomplete;
            scan.missing += req.missing;
            scan.problems.extend(req.problems);
        }
    }
    scan
}

/// The row of `p` with these settings (as the runtime of this build follows them).
pub fn row(p: &'static Package, cfg: &Config, disk: &dyn Disk) -> Row {
    let scan = scan_with_requirements(p, disk);
    let (standing, label) = need::standing(p, cfg, scan.state);
    let on_disk = |q: &Package| Package::by_id(q.id).is_some_and(|q| disk.on_disk(q));
    // A requirement of another group stays: it has its own row there, and removing the
    // wake word must not take speech recognition's Silero VAD.
    let removal: Vec<&'static Package> = if disk.on_disk(p) {
        crate::removal_plan_by(p, on_disk)
            .into_iter()
            .filter(|q| q.id == p.id || owner(q).map(|m| m.id) == owner(p).map(|m| m.id))
            .collect()
    } else {
        Vec::new()
    };
    let dependents: Vec<&'static Package> = p
        .required_by()
        .into_iter()
        .filter(|d| disk.on_disk(d))
        .collect();
    let (size, with) = if scan.state == State::Complete {
        let with: Vec<&'static Package> =
            removal.iter().copied().filter(|q| q.id != p.id).collect();
        (
            p.total_size() + with.iter().map(|q| q.total_size()).sum::<u64>(),
            with,
        )
    } else {
        let own = disk.scan(p);
        let own_missing = if own.state == State::Missing {
            p.total_size()
        } else {
            own.missing
        };
        let with: Vec<&'static Package> = p
            .requirements()
            .into_iter()
            .filter(|r| disk.scan(r).state != State::Complete)
            .collect();
        (
            own_missing + with.iter().map(|r| disk.scan(r).missing).sum::<u64>(),
            with,
        )
    };
    Row {
        package: p,
        state: scan.state,
        standing,
        label,
        size,
        with,
        removal,
        dependents,
        problems: scan.problems,
    }
}

/// The rows of `m`'s group: its packages that this build offers (`offered`), without those
/// that only serve others of the group unless one is left on the disk alone.
pub fn rows(
    m: &Module,
    cfg: &Config,
    disk: &dyn Disk,
    offered: &dyn Fn(&Package) -> bool,
) -> Vec<Row> {
    m.packages
        .iter()
        .filter_map(|id| Package::by_id(id))
        .filter(|p| offered(p))
        .filter(|p| {
            !part_of_others(p)
                || (disk.on_disk(p) && !p.required_by().iter().any(|d| disk.on_disk(d)))
        })
        .map(|p| row(p, cfg, disk))
        .collect()
}

/// The state in the group's heading: "Englisch fehlt", "Installiert", "Nicht installiert".
/// Only what the settings need asks for attention.
pub fn summary(m: &Module, rows: &[Row]) -> (String, Tone) {
    let lacking: Vec<&Row> = rows
        .iter()
        .filter(|r| {
            matches!(
                r.standing,
                Standing::Needed | Standing::Incomplete { needed: true }
            )
        })
        .collect();
    if !lacking.is_empty() {
        if m.id == "tts" {
            let langs: Vec<String> = lacking
                .iter()
                .filter_map(|r| match r.package.languages {
                    Languages::Only(&[code]) => Some(language_name(code)),
                    _ => None,
                })
                .collect();
            if !langs.is_empty() {
                let text = if langs.len() == 1 {
                    tr!("{lang} fehlt", "{lang} missing", lang = langs[0])
                } else {
                    tr!(
                        "{langs} fehlen",
                        "{langs} missing",
                        langs = langs.join(tr!(" und ", " and "))
                    )
                };
                return (text, Tone::Caution);
            }
        }
        let text = if lacking.iter().all(|r| r.standing == Standing::Needed)
            && !rows
                .iter()
                .any(|r| r.state == State::Complete && need_counts(r))
        {
            tr!("Nicht installiert", "Not installed")
        } else {
            tr!("Unvollständig", "Incomplete")
        };
        return (text.into(), Tone::Caution);
    }
    if rows.iter().any(|r| r.state == State::Complete) {
        (tr!("Installiert", "Installed").into(), Tone::Success)
    } else {
        (
            tr!("Nicht installiert", "Not installed").into(),
            Tone::Neutral,
        )
    }
}

/// A complete row that the settings use: with a missing one next to it, the group is
/// incomplete rather than not installed.
fn need_counts(r: &Row) -> bool {
    r.standing == Standing::InUse
}

/// What "Installieren …" of `m` downloads with these settings: what the module needs and
/// the optional packages of the chosen languages (the own voices), each with its
/// requirements, without what is complete.
pub fn install_plan(m: &Module, cfg: &Config, disk: &dyn Disk) -> Vec<&'static Package> {
    let mut ids = (m.required)(cfg);
    ids.extend((m.optional)(cfg));
    download_plan(&ids)
        .into_iter()
        .filter(|p| disk.scan(p).state != State::Complete)
        .collect()
}

/// What downloading `p` alone fetches: it and its requirements that are not complete.
pub fn package_plan(p: &'static Package, disk: &dyn Disk) -> Vec<&'static Package> {
    download_plan(&[p.id])
        .into_iter()
        .filter(|q| disk.scan(q).state != State::Complete)
        .collect()
}

/// Bytes a plan fetches.
pub fn plan_size(plan: &[&'static Package], disk: &dyn Disk) -> u64 {
    plan.iter()
        .map(|p| {
            let s = disk.scan(p);
            if s.state == State::Missing {
                p.total_size()
            } else {
                s.missing
            }
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::i18n::{Lang, scoped};
    use std::collections::HashMap;

    /// A disk as a table: complete, incomplete (half of the first file) or missing.
    struct Table(HashMap<&'static str, State>);

    impl Table {
        fn new(entries: &[(&'static str, State)]) -> Table {
            Table(entries.iter().copied().collect())
        }
    }

    impl Disk for Table {
        fn scan(&self, p: &'static Package) -> Scan {
            let state = self.0.get(p.id).copied().unwrap_or(State::Missing);
            let total = p.total_size();
            let (present, missing) = match state {
                State::Complete => (total, 0),
                State::Missing => (0, total),
                State::Incomplete => (total - p.files[0].size, p.files[0].size),
            };
            Scan {
                state,
                present,
                missing,
                problems: if state == State::Complete {
                    Vec::new()
                } else {
                    vec![format!("{} fehlt", p.id)]
                },
            }
        }
    }

    fn pkg(id: &str) -> &'static Package {
        Package::by_id(id).unwrap()
    }

    fn module(id: &str) -> &'static Module {
        Module::by_id(id).unwrap()
    }

    fn ids(v: &[&'static Package]) -> Vec<&'static str> {
        v.iter().map(|p| p.id).collect()
    }

    fn row_ids(rows: &[Row]) -> Vec<&'static str> {
        rows.iter().map(|r| r.package.id).collect()
    }

    fn all(_: &Package) -> bool {
        true
    }

    /// Speech output on, both languages chosen, speech recognition and the wake word on.
    fn config() -> Config {
        let mut c = Config::default();
        c.runtime.languages = vec!["de".into(), "en".into()];
        c.runtime.tts.enabled = true;
        c.runtime.stt.enabled = true;
        c.runtime.wakeword.enabled = true;
        c.wakeword.enabled = true;
        c
    }

    #[test]
    fn every_package_has_one_group_and_a_short_name() {
        let mut names = Vec::new();
        for p in crate::PACKAGES {
            let m = owner(p).unwrap_or_else(|| panic!("{} has no module", p.id));
            assert!(ORDER.contains(&m.id), "{}", m.id);
            for lang in Lang::ALL {
                let _l = scoped(lang);
                let name = short_name(p);
                assert!(!name.is_empty() && !name.contains(": "), "{name}");
                names.push(format!("{lang:?}{name}"));
            }
        }
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count, "short names repeat");
        // Every module with a model has a group, in the order of the sidebar.
        let with_models: Vec<&str> = MODULES
            .iter()
            .filter(|m| !m.packages.is_empty())
            .map(|m| m.id)
            .collect();
        assert_eq!(ORDER.len(), with_models.len());
    }

    #[test]
    fn the_decoder_lives_in_the_voices_and_silero_vad_with_speech_recognition() {
        let cfg = config();
        let empty = Table::new(&[]);
        assert!(part_of_others(pkg("tts-pocket-mimi")));
        assert!(!part_of_others(pkg("vad")), "the wake word needs it too");
        assert_eq!(
            row_ids(&rows(module("tts"), &cfg, &empty, &all)),
            ["tts-pocket-de", "tts-pocket-en"]
        );
        assert_eq!(
            row_ids(&rows(module("stt"), &cfg, &empty, &all)),
            ["vad", "parakeet", "whisper"]
        );
        assert_eq!(
            row_ids(&rows(module("wakeword"), &cfg, &empty, &all)),
            ["wakeword"]
        );
        assert_eq!(ids(&borrowed(module("wakeword"))), ["vad"]);
        assert!(borrowed(module("tts")).is_empty());
        assert!(borrowed(module("stt")).is_empty());
        let also: Vec<&str> = also_for(pkg("vad")).iter().map(|m| m.id).collect();
        assert_eq!(also, ["wakeword"]);
        assert!(also_for(pkg("tts-pocket-mimi")).is_empty());
        // Builds without Whisper leave it out.
        let no_whisper = |p: &Package| p.id != "whisper";
        assert_eq!(
            row_ids(&rows(module("stt"), &cfg, &empty, &no_whisper)),
            ["vad", "parakeet"]
        );

        // A decoder left alone on the disk shows, so it can be removed.
        let orphan = Table::new(&[("tts-pocket-mimi", State::Complete)]);
        let r = rows(module("tts"), &cfg, &orphan, &all);
        assert_eq!(
            row_ids(&r),
            ["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"]
        );
        let with_voice = Table::new(&[
            ("tts-pocket-mimi", State::Complete),
            ("tts-pocket-de", State::Complete),
        ]);
        assert_eq!(
            row_ids(&rows(module("tts"), &cfg, &with_voice, &all)),
            ["tts-pocket-de", "tts-pocket-en"]
        );
    }

    #[test]
    fn sizes_count_the_requirements_a_download_fetches_or_a_removal_frees() {
        let _l = scoped(Lang::De);
        let cfg = config();
        let mimi = pkg("tts-pocket-mimi").total_size();
        let de = pkg("tts-pocket-de").total_size();
        let en = pkg("tts-pocket-en").total_size();

        // Nothing there: the first voice brings the decoder.
        let r = row(pkg("tts-pocket-de"), &cfg, &Table::new(&[]));
        assert_eq!((r.size, ids(&r.with)), (de + mimi, vec!["tts-pocket-mimi"]));
        assert_eq!(
            r.size_text(),
            format!("{} inkl. Audio-Decoder (Pocket TTS)", human_size(de + mimi))
        );
        assert_eq!(r.standing, Standing::Needed);

        // German there: English comes alone, German counts the decoder it would take along.
        let disk = Table::new(&[
            ("tts-pocket-mimi", State::Complete),
            ("tts-pocket-de", State::Complete),
        ]);
        let r = row(pkg("tts-pocket-en"), &cfg, &disk);
        assert_eq!((r.size, r.with.len()), (en, 0));
        assert_eq!(r.size_text(), human_size(en));
        let r = row(pkg("tts-pocket-de"), &cfg, &disk);
        assert_eq!((r.size, ids(&r.with)), (de + mimi, vec!["tts-pocket-mimi"]));
        assert_eq!(ids(&r.removal), ["tts-pocket-de", "tts-pocket-mimi"]);

        // Both there: each frees only itself; the decoder stays for the other.
        let both = Table::new(&[
            ("tts-pocket-mimi", State::Complete),
            ("tts-pocket-de", State::Complete),
            ("tts-pocket-en", State::Complete),
        ]);
        let r = row(pkg("tts-pocket-de"), &cfg, &both);
        assert_eq!((r.size, ids(&r.removal)), (de, vec!["tts-pocket-de"]));

        // The wake word with Silero VAD missing: incomplete, completing fetches VAD.
        let disk = Table::new(&[("wakeword", State::Complete)]);
        let r = row(pkg("wakeword"), &cfg, &disk);
        assert_eq!(r.state, State::Incomplete);
        assert_eq!(r.standing, Standing::Incomplete { needed: true });
        assert_eq!(
            (r.size, ids(&r.with)),
            (pkg("vad").total_size(), vec!["vad"])
        );
        assert!(
            r.problems.iter().any(|p| p.contains("vad")),
            "{:?}",
            r.problems
        );
        assert_eq!(
            r.size_text(),
            format!(
                "Es fehlen {}, darunter Sprachpausen (Silero VAD)",
                human_size(pkg("vad").total_size())
            )
        );
    }

    #[test]
    fn need_and_presence_per_group() {
        let _l = scoped(Lang::De);
        let mut cfg = config();
        let disk = Table::new(&[
            ("ocr", State::Complete),
            ("vad", State::Complete),
            ("parakeet", State::Complete),
            ("tts-pocket-mimi", State::Complete),
            ("tts-pocket-de", State::Complete),
            ("embed-e5", State::Complete),
        ]);
        let group = |id: &str, cfg: &Config| {
            let m = module(id);
            let r = rows(m, cfg, &disk, &all);
            let standings: Vec<(&str, Standing)> =
                r.iter().map(|r| (r.package.id, r.standing)).collect();
            (summary(m, &r), standings)
        };

        let (head, rows) = group("tts", &cfg);
        assert_eq!(head, ("Englisch fehlt".to_string(), Tone::Caution));
        assert_eq!(
            rows,
            [
                ("tts-pocket-de", Standing::InUse),
                ("tts-pocket-en", Standing::Needed)
            ]
        );

        let (head, rows) = group("stt", &cfg);
        assert_eq!(head.1, Tone::Success);
        assert_eq!(
            rows,
            [
                ("vad", Standing::InUse),
                ("parakeet", Standing::InUse),
                ("whisper", Standing::NotInstalled)
            ]
        );

        // The embedding variant not chosen is installed, not in use; the chosen one is missing.
        let (head, rows) = group("embed", &cfg);
        assert_eq!(head, ("Nicht installiert".to_string(), Tone::Caution));
        assert_eq!(
            rows,
            [
                ("embed-gemma", Standing::Needed),
                ("embed-e5", Standing::Unused)
            ]
        );

        // A module that is off asks for nothing.
        cfg.runtime.tts.enabled = false;
        let (head, rows) = group("tts", &cfg);
        assert_eq!(head, ("Installiert".to_string(), Tone::Success));
        assert_eq!(
            rows,
            [
                ("tts-pocket-de", Standing::Unused),
                ("tts-pocket-en", Standing::NotInstalled)
            ]
        );
        cfg.runtime.photos.enabled = false;
        assert_eq!(
            group("photos", &cfg).0,
            ("Nicht installiert".to_string(), Tone::Neutral)
        );

        // Deselecting a language deletes nothing: the package is installed, not in use.
        let mut cfg = config();
        cfg.runtime.languages = vec!["en".into()];
        let (head, rows) = group("tts", &cfg);
        assert_eq!(head.0, "Englisch fehlt");
        assert_eq!(rows[0], ("tts-pocket-de", Standing::Unused));

        let _l = scoped(Lang::En);
        let mut cfg = config();
        cfg.runtime.languages = vec!["de".into(), "en".into()];
        let disk = Table::new(&[]);
        let r = rows_of("tts", &cfg, &disk);
        assert_eq!(summary(module("tts"), &r).0, "German and English missing");
    }

    fn rows_of(id: &str, cfg: &Config, disk: &dyn Disk) -> Vec<Row> {
        rows(module(id), cfg, disk, &all)
    }

    #[test]
    fn removing_offers_itself_only_where_it_breaks_nothing() {
        let cfg = config();
        // Silero VAD under the wake word: removing it alone would break the wake word.
        let disk = Table::new(&[("vad", State::Complete), ("wakeword", State::Complete)]);
        let vad = row(pkg("vad"), &cfg, &disk);
        assert_eq!(ids(&vad.dependents), ["wakeword"]);
        assert!(!vad.removable_in_row());
        // The wake word goes alone: Silero VAD belongs to speech recognition.
        let ww = row(pkg("wakeword"), &cfg, &disk);
        assert_eq!(ids(&ww.removal), ["wakeword"]);
        assert_eq!(ww.size, pkg("wakeword").total_size());

        // A voice in use still offers "Entfernen": voices are optional.
        let voices = Table::new(&[
            ("tts-pocket-mimi", State::Complete),
            ("tts-pocket-de", State::Complete),
        ]);
        assert!(row(pkg("tts-pocket-de"), &cfg, &voices).removable_in_row());
        // A needed model keeps it in its details only; one not needed offers it in the row.
        let disk = Table::new(&[
            ("embed-gemma", State::Complete),
            ("embed-e5", State::Complete),
        ]);
        assert!(!row(pkg("embed-gemma"), &cfg, &disk).removable_in_row());
        assert!(row(pkg("embed-e5"), &cfg, &disk).removable_in_row());
        // Nothing there, nothing to remove.
        assert!(
            row(pkg("photos"), &cfg, &Table::new(&[]))
                .removal
                .is_empty()
        );
    }

    #[test]
    fn installing_a_module_fetches_requirements_first_and_skips_what_is_there() {
        let cfg = config();
        let empty = Table::new(&[]);
        assert_eq!(
            ids(&install_plan(module("wakeword"), &cfg, &empty)),
            ["vad", "wakeword"]
        );
        assert_eq!(
            ids(&install_plan(module("stt"), &cfg, &empty)),
            ["vad", "parakeet"]
        );
        assert_eq!(
            ids(&install_plan(module("tts"), &cfg, &empty)),
            ["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"]
        );
        let disk = Table::new(&[
            ("vad", State::Complete),
            ("tts-pocket-mimi", State::Complete),
            ("tts-pocket-de", State::Complete),
        ]);
        assert_eq!(
            ids(&install_plan(module("wakeword"), &cfg, &disk)),
            ["wakeword"]
        );
        assert_eq!(
            ids(&install_plan(module("tts"), &cfg, &disk)),
            ["tts-pocket-en"]
        );
        // Without chosen languages speech output needs nothing of its own.
        let mut quiet = config();
        quiet.runtime.languages.clear();
        assert!(install_plan(module("tts"), &quiet, &empty).is_empty());

        // One package: its missing requirements come first.
        assert_eq!(
            ids(&package_plan(pkg("tts-pocket-en"), &empty)),
            ["tts-pocket-mimi", "tts-pocket-en"]
        );
        assert_eq!(ids(&package_plan(pkg("vad"), &empty)), ["vad"]);
        let plan = package_plan(pkg("wakeword"), &empty);
        assert_eq!(
            plan_size(&plan, &empty),
            pkg("vad").total_size() + pkg("wakeword").total_size()
        );
        let half = Table::new(&[("wakeword", State::Incomplete)]);
        let plan = package_plan(pkg("wakeword"), &half);
        assert_eq!(
            plan_size(&plan, &half),
            pkg("vad").total_size() + pkg("wakeword").files[0].size
        );
    }

    #[test]
    fn a_real_folder_is_a_disk() {
        let dir = emberwick_core::files::TestDir::new("groups-disk");
        let r = row(pkg("vad"), &Config::default(), &dir.path().to_path_buf());
        assert_eq!(r.state, State::Missing);
        assert_eq!(r.size, pkg("vad").total_size());
        let scan = pkg("vad").scan(dir.path());
        assert_eq!(scan.missing, pkg("vad").total_size());
    }
}
