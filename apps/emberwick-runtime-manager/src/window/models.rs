//! The page Models: the packages in the group of their module with need × presence
//! (`emberwick_models::groups`), removal, and installing a module or a package after a
//! confirmation that names size, requirements and terms (`--install`, "Installieren …").

use std::path::Path;
use std::rc::Rc;

use emberwick_core::config::Config;
use emberwick_core::{info, tr, warn};
use emberwick_models::groups::{self, Row};
use emberwick_models::modules::Module;
use emberwick_models::need;
use emberwick_models::{Package, State, human_size};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::scans::Scans;
use super::{
    COMPLETE, CAUTION, CRITICAL, Ctl, FAILED, GOOD, INCOMPLETE, MISSING, NEUTRAL, REMOVING,
    confirm_with_link, credit, demo_only, end_job, offered, set_package_row, show_local,
    show_remote, start_job, toast, tone_of, with,
};
use crate::install::Target;
use crate::{ManagerState, ManagerWindow, ModelGroupRow, ModelsState, PackageRow, pages};

/// One list per group in the order of [`groups::ORDER`], refreshed in place.
pub fn group_models() -> (Rc<VecModel<ModelGroupRow>>, Vec<Rc<VecModel<PackageRow>>>) {
    let rows: Vec<Rc<VecModel<PackageRow>>> = groups::ORDER.iter().map(|_| Rc::new(VecModel::default())).collect();
    let heads = Rc::new(VecModel::from(
        groups::ORDER
            .iter()
            .zip(&rows)
            .map(|(id, packages)| ModelGroupRow {
                id: (*id).into(),
                packages: ModelRc::from(packages.clone()),
                ..ModelGroupRow::default()
            })
            .collect::<Vec<_>>(),
    ));
    (heads, rows)
}

/// The groups, the models folder and what else lies in it.
pub fn show(ui: &ManagerWindow, c: &Ctl, followed: &Config, scans: &Scans) {
    let dir = scans.dir();
    for (i, id) in groups::ORDER.iter().enumerate() {
        let Some(m) = Module::by_id(id) else { continue };
        let rows = groups::rows(m, followed, scans, &|p| offered(p));
        let (status, tone) = groups::summary(m, &rows);
        let head = ModelGroupRow {
            title: m.name().into(),
            status: status.into(),
            tone: tone_of(tone),
            note: group_note(m).into(),
            ..c.groups.row_data(i).unwrap_or_default()
        };
        if c.groups.row_data(i).is_none_or(|old| old != head) {
            c.groups.set_row_data(i, head);
        }
        let package_rows: Vec<PackageRow> = rows
            .iter()
            .map(|r| {
                // A running job owns its row until it finishes.
                if c.jobs.contains_key(r.package.id)
                    && let Some(row) = c.group_rows[i].iter().find(|x| x.id == r.package.id)
                {
                    return row;
                }
                package_row(r, dir, c.bad.get(r.package.id))
            })
            .collect();
        emberwick_fluent::rows::update_eq(&c.group_rows[i], package_rows);
    }
    let state = ui.global::<ModelsState>();
    state.set_models_dir(dir.display().to_string().into());
    let present: u64 = emberwick_models::PACKAGES.iter().map(|p| scans.of(p).present).sum();
    let mut storage = tr!("Belegt {size}", "In use: {size}", size = human_size(present));
    if let Some(free) = emberwick_models::free_disk_space(dir) {
        storage.push_str(&tr!(" · frei {size}", " · {size} free", size = human_size(free)));
    }
    state.set_storage(storage.into());
    let extra = emberwick_models::extra_files(dir);
    state.set_extra(if extra.is_empty() {
        SharedString::new()
    } else {
        let mut lines: Vec<String> = extra
            .iter()
            .take(12)
            .map(|(rel, size)| format!("{rel}  ({})", human_size(*size)))
            .collect();
        if extra.len() > 12 {
            lines.push(tr!("… und {n} weitere", "… and {n} more", n = extra.len() - 12));
        }
        lines.join("\n").into()
    });
}

/// Under a group's packages.
fn group_note(m: &Module) -> String {
    match m.id {
        "tts" => tr!(
            "Ohne eigene Stimmen liest Windows mit seinen Stimmen vor.",
            "Without own voices, Windows reads aloud with its voices."
        )
        .into(),
        "embed" => tr!(
            "Verwendet wird das gewählte Modell. EmbeddingGemma bettet 2.000 Notizen in etwa 15 Minuten ein, multilingual-e5 in etwa einer. Ein Wechsel bettet alle Notizen der freigegebenen Ordner mit dem neuen Modell neu ein, nur am Netzteil. Bis das fertig ist, findet die Suche nach Bedeutung in einem Ordner nichts; die Suche nach Stichworten geht weiter. Die Notizen werden dafür nicht neu gelesen.",
            "The chosen model is used. EmbeddingGemma embeds 2,000 notes in about 15 minutes, multilingual-e5 in about one. Switching embeds every note of the shared folders again with the new model, only on AC power. Until that is done, searching a folder by meaning finds nothing; keyword search keeps working. The notes aren't read again for this."
        )
        .into(),
        _ => groups::borrowed(m)
            .iter()
            .filter_map(|p| groups::owner(p).map(|o| (p, o)))
            .map(|(p, o)| {
                tr!(
                    "Nutzt {package} aus der {module}.",
                    "Uses {package} from {module}.",
                    package = groups::short_name(p),
                    module = o.name()
                )
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn package_row(r: &Row, dir: &Path, bad: Option<&Vec<String>>) -> PackageRow {
    let p = r.package;
    let (state, status) = match (r.state, bad) {
        (_, Some(bad)) if !bad.is_empty() => (
            FAILED,
            tr!(
                "Beschädigt: {files}. „Ergänzen“ lädt die Dateien neu.",
                "Damaged: {files}. \"Complete\" downloads them again.",
                files = bad.join(", ")
            ),
        ),
        (State::Complete, _) => (COMPLETE, String::new()),
        (State::Missing, _) if !p.published => (
            MISSING,
            tr!(
                "Das Paket wird erst nach der Prüfung der Lizenz veröffentlicht.",
                "The package is published once its licence has been reviewed."
            )
            .to_string(),
        ),
        // The badge says it is missing and whether that matters.
        (State::Missing, _) => (MISSING, String::new()),
        // The badge says "Unvollständig"; the line says what is wrong.
        (State::Incomplete, _) => (INCOMPLETE, r.problems.join(", ")),
    };
    let (standing, tone) = if state == FAILED {
        (tr!("Beschädigt", "Damaged").to_string(), CRITICAL)
    } else {
        (r.label.clone(), tone_of(r.standing.tone()))
    };
    PackageRow {
        id: p.id.into(),
        name: groups::short_name(p).into(),
        purpose: p.purpose.get().into(),
        size: human_size(r.size).into(),
        facts: format!("{} · {}", r.size_text(), credit(p)).into(),
        state,
        status: status.into(),
        terms: p.terms.as_ref().map(|t| t.note.get()).unwrap_or_default().into(),
        published: p.published,
        progress: 0.0,
        standing: standing.into(),
        standing_tone: tone,
        removable: r.removable_in_row(),
        can_remove: !r.removal.is_empty() && r.dependents.is_empty(),
        note: package_note(p).into(),
        location: dir.join(p.folder.replace('/', "\\")).display().to_string().into(),
        files: p.file_list(dir).into(),
        choice: match p.id {
            "embed-gemma" => 0,
            "embed-e5" => 1,
            _ => -1,
        },
    }
}

/// What a package shares with others, in its details.
fn package_note(p: &Package) -> String {
    let mut parts: Vec<String> = Vec::new();
    for r in p.requirements().into_iter().filter(|r| groups::part_of_others(r)) {
        parts.push(shared(r));
    }
    if groups::part_of_others(p) {
        parts.push(shared(p));
    }
    let also: Vec<&str> = groups::also_for(p).iter().map(|m| m.name()).collect();
    if !also.is_empty() {
        parts.push(tr!(
            "Auch das Modul {modules} braucht es; es bleibt, solange ein Paket davon installiert ist.",
            "The {modules} module needs it as well; it stays while a package of it is installed.",
            modules = also.join(", ")
        ));
    }
    parts.join(" ")
}

/// A requirement without a row of its own, in its dependents' details.
fn shared(r: &Package) -> String {
    if r.id == "tts-pocket-mimi" {
        return tr!(
            "Gemeinsamer Audio-Decoder ({size}): wird mit der ersten Sprache geladen und mit der letzten entfernt.",
            "Shared audio decoder ({size}): downloaded with the first language and removed with the last.",
            size = human_size(r.total_size())
        );
    }
    tr!(
        "Braucht {name} ({size}): kommt mit dem ersten Paket, das es braucht, und geht mit dem letzten.",
        "Needs {name} ({size}): comes with the first package that needs it and goes with the last.",
        name = groups::short_name(r),
        size = human_size(r.total_size())
    )
}

/// Shows the page Models at `group`.
pub fn go_to_group(ui: &ManagerWindow, group: &str) {
    ui.global::<ModelsState>().set_focus(group.into());
    let state = ui.global::<ManagerState>();
    if state.get_page() != pages::MODELS {
        state.invoke_go(pages::MODELS);
    }
}

/// `--install`, or "Installieren …" of a module: the page Models at the group, then the
/// confirmation.
pub fn install_target(ui: &ManagerWindow, target: Target) {
    go_to_group(ui, target.group());
    match target {
        Target::Module(id) => ask_install(ui, id),
        Target::Package(id) => ask_package(ui, id),
        Target::Llm => super::llm::ask_setup(ui),
    }
}

fn followed_and_scans() -> (Config, Scans) {
    let config = with(|c| c.followed()).unwrap_or_default();
    (config, Scans::new(emberwick_core::paths::models_dir()))
}

fn ask_install(ui: &ManagerWindow, id: &str) {
    let Some(m) = Module::by_id(id) else { return };
    if with(|c| c.jobs.contains_key(m.id)).unwrap_or(false) {
        return;
    }
    let (config, scans) = followed_and_scans();
    let plan = groups::install_plan(m, &config, &scans);
    if plan.is_empty() {
        toast(
            ui,
            &tr!("{name}: Alle Modelle sind da.", "{name}: all models are there.", name = m.name()),
            GOOD,
        );
        return;
    }
    ask_plan(
        ui,
        &tr!("{name} installieren?", "Install {name}?", name = m.name()),
        &plan,
        &scans,
        &format!("install:{id}"),
    );
}

fn ask_package(ui: &ManagerWindow, id: &str) {
    let Some(p) = Package::by_id(id) else { return };
    let (_, scans) = followed_and_scans();
    let plan = groups::package_plan(p, &scans);
    if plan.is_empty() {
        toast(
            ui,
            &tr!("{name} ist schon da.", "{name} is already there.", name = groups::short_name(p)),
            GOOD,
        );
        return;
    }
    ask_plan(
        ui,
        &tr!("{name} herunterladen?", "Download {name}?", name = groups::short_name(p)),
        &plan,
        &scans,
        &format!("download:{id}"),
    );
}

/// What the confirmation of a download lists: each package with its size, the total, the
/// free space and the terms; the first terms behind "Bedingungen lesen".
pub fn plan_text(plan: &[&'static Package], scans: &Scans) -> (String, Option<&'static str>) {
    let lines: Vec<String> = plan
        .iter()
        .map(|p| {
            let size = groups::plan_size(&[*p], scans);
            format!("· {}: {}", groups::short_name(p), human_size(size))
        })
        .collect();
    let total = groups::plan_size(plan, scans);
    let mut text = tr!(
        "Heruntergeladen wird:\n{lines}",
        "To be downloaded:\n{lines}",
        lines = lines.join("\n")
    );
    let free = emberwick_models::free_disk_space(scans.dir());
    text.push_str("\n\n");
    text.push_str(&match free {
        Some(free) => tr!(
            "Zusammen {total}; frei sind {free}.",
            "{total} in all; {free} are free.",
            total = human_size(total),
            free = human_size(free)
        ),
        None => tr!("Zusammen {total}.", "{total} in all.", total = human_size(total)),
    });
    let mut link = None;
    for t in plan.iter().filter_map(|p| p.terms.as_ref()) {
        text.push_str("\n\n");
        text.push_str(t.note.get());
        link.get_or_insert(t.url);
    }
    (text, link)
}

fn ask_plan(ui: &ManagerWindow, title: &str, plan: &[&'static Package], scans: &Scans, action: &str) {
    let (text, link) = plan_text(plan, scans);
    confirm_with_link(
        ui,
        title,
        &text,
        tr!("Herunterladen", "Download"),
        action,
        link.map(|url| (tr!("Bedingungen lesen", "Read the terms"), url.to_string())),
    );
}

/// After the confirmation: downloads what the module needs.
pub fn install(ui: &ManagerWindow, id: &str) {
    if demo_only(ui) {
        return;
    }
    let Some(m) = Module::by_id(id) else { return };
    let (config, scans) = followed_and_scans();
    let plan = groups::install_plan(m, &config, &scans);
    super::download(ui, &plan, Some(m.id));
}

/// After the confirmation: one package; its requirements come along.
pub fn download_package(ui: &ManagerWindow, id: &str) {
    if let Some(p) = Package::by_id(id) {
        super::download(ui, &[p], None);
    }
}

pub fn ask_remove(ui: &ManagerWindow, id: &str) {
    let Some(p) = Package::by_id(id) else { return };
    let (config, scans) = followed_and_scans();
    let r = groups::row(p, &config, &scans);
    if r.removal.is_empty() {
        return;
    }
    if !r.dependents.is_empty() {
        let names: Vec<&str> = r.dependents.iter().map(|d| groups::short_name(d)).collect();
        toast(
            ui,
            &tr!(
                "{names} braucht es noch.",
                "{names} still needs it.",
                names = names.join(", ")
            ),
            CAUTION,
        );
        return;
    }
    let lines: Vec<String> = r
        .removal
        .iter()
        .map(|q| format!("· {}: {}", groups::short_name(q), human_size(scans.of(q).present)))
        .collect();
    let mut text = tr!("Gelöscht wird:\n{lines}", "To be deleted:\n{lines}", lines = lines.join("\n"));
    if need::needed(p, &config) {
        text.push_str("\n\n");
        text.push_str(&tr!(
            "{purpose} braucht es; danach fehlt es dort, bis du es wieder herunterlädst. Ist das Modul gerade geladen, schalte es vorher aus.",
            "{purpose} needs it; it is missing there until you download it again. If the module is loaded right now, turn it off first.",
            purpose = need::purpose(p, &config)
        ));
    }
    confirm_with_link(
        ui,
        &tr!("{name} entfernen?", "Remove {name}?", name = groups::short_name(p)),
        &text,
        tr!("Entfernen", "Remove"),
        &format!("remove:{id}"),
        None,
    );
}

/// After the confirmation: deletes the package and the requirements of its group nothing
/// else needs, as the confirmation listed them.
pub fn remove(ui: &ManagerWindow, id: &str) {
    if demo_only(ui) {
        return;
    }
    let Some(p) = Package::by_id(id) else { return };
    let (config, scans) = followed_and_scans();
    let plan = groups::row(p, &config, &scans).removal;
    if plan.is_empty() || start_job(p.id).is_none() {
        return;
    }
    set_package_row(p.id, |r| {
        r.state = REMOVING;
        r.progress = 0.0;
        r.standing = tr!("Wird entfernt …", "Removing…").into();
        r.standing_tone = super::ACCENT;
    });
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let dir = emberwick_core::paths::models_dir();
        let mut removed = emberwick_models::remove::Removed::default();
        for q in &plan {
            emberwick_models::remove::remove_files(q, &dir, &mut removed);
            removed.packages.push(q.id);
        }
        info!(
            "Entfernt: {} ({} Dateien, {} Bytes)",
            removed.packages.join(", "),
            removed.files,
            removed.bytes
        );
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(p.id);
            with(|c| {
                for id in &removed.packages {
                    c.bad.remove(id);
                }
            });
            show_local(&ui);
            show_remote(&ui);
            if let Some(problem) = removed.problems.first() {
                warn!("Entfernen unvollständig: {}", removed.problems.join("; "));
                toast(
                    &ui,
                    &tr!(
                        "Nicht alles ließ sich löschen: {problem}. Ist das Modul gerade geladen? Schalte es aus und versuch es noch einmal.",
                        "Not everything could be deleted: {problem}. Is the module loaded right now? Turn it off and try again.",
                        problem = problem
                    ),
                    CAUTION,
                );
            } else {
                toast(
                    &ui,
                    &tr!(
                        "{name} ist entfernt; {size} sind frei geworden.",
                        "{name} is removed; {size} were freed.",
                        name = groups::short_name(p),
                        size = human_size(removed.bytes)
                    ),
                    NEUTRAL,
                );
            }
        });
    });
}

/// "Ordner öffnen" of a package, or the models folder.
pub fn open_folder(ui: &ManagerWindow, id: &str) {
    let dir = emberwick_core::paths::models_dir();
    let target = Package::by_id(id)
        .map(|p| dir.join(p.folder.replace('/', "\\")))
        .filter(|p| emberwick_core::files::is_dir(p))
        .unwrap_or(dir);
    if !super::open_folder(&target) {
        toast(
            ui,
            tr!("Der Ordner existiert noch nicht.", "The folder doesn't exist yet."),
            NEUTRAL,
        );
    }
}

pub fn open_link(ui: &ManagerWindow, url: &str) {
    if !emberwick_ui::clipboard::open_url(url) {
        toast(ui, tr!("Der Link kann nicht geöffnet werden.", "Can't open the link."), CAUTION);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::files::TestDir;
    use emberwick_core::i18n::{Lang, scoped};

    #[test]
    fn the_confirmation_names_requirements_sizes_and_terms() {
        let _l = scoped(Lang::De);
        let dir = TestDir::new("manager-plan");
        let scans = Scans::new(dir.path().to_path_buf());
        let en = Package::by_id("tts-pocket-en").unwrap();
        let plan = groups::package_plan(en, &scans);
        let (text, link) = plan_text(&plan, &scans);
        assert!(text.contains("Audio-Decoder (Pocket TTS)"), "{text}");
        assert!(text.contains("Eigene Stimmen Englisch"), "{text}");
        assert!(text.contains(&human_size(en.total_size_with_requirements())), "{text}");
        assert_eq!(link, None);
        let gemma = Package::by_id("embed-gemma").unwrap();
        let (text, link) = plan_text(&groups::package_plan(gemma, &scans), &scans);
        assert_eq!(link, gemma.terms.as_ref().map(|t| t.url));
        assert!(text.contains(gemma.terms.as_ref().unwrap().note.get()), "{text}");
    }

    #[test]
    fn details_say_what_a_package_shares() {
        let _l = scoped(Lang::De);
        let de = Package::by_id("tts-pocket-de").unwrap();
        assert!(package_note(de).starts_with("Gemeinsamer Audio-Decoder"), "{}", package_note(de));
        let vad = Package::by_id("vad").unwrap();
        assert!(package_note(vad).contains("Weckwort"), "{}", package_note(vad));
        assert_eq!(package_note(Package::by_id("ocr").unwrap()), "");
        let wake = Module::by_id("wakeword").unwrap();
        assert_eq!(group_note(wake), "Nutzt Sprachpausen (Silero VAD) aus der Spracherkennung.");
        for lang in Lang::ALL {
            let _l = scoped(lang);
            for id in groups::ORDER {
                let m = Module::by_id(id).unwrap();
                let _ = group_note(m);
            }
        }
    }

    /// The download `--install vad` starts once confirmed, with the manager's own file
    /// policy, into the folder `EMBERWICK_MODELS_DIR` names. Config and data folders must be
    /// overridden as well: the policy writes the log there. Never the real folders.
    #[test]
    #[ignore = "downloads 2.2 MB; set EMBERWICK_MODELS_DIR, _CONFIG_DIR and _DATA_DIR to throwaway folders"]
    fn install_vad_downloads_what_the_confirmation_lists() {
        use emberwick_core::paths;
        use std::sync::atomic::AtomicBool;
        for var in [paths::ENV_MODELS_DIR, paths::ENV_CONFIG_DIR, paths::ENV_DATA_DIR] {
            let value = std::env::var(var).unwrap_or_default();
            assert!(value.contains("scratchpad"), "{var} must name a throwaway folder: {value:?}");
        }
        let dir = std::path::PathBuf::from(std::env::var_os(paths::ENV_MODELS_DIR).unwrap());
        assert_eq!(paths::models_dir(), dir, "the override must be what the code uses");
        emberwick_core::files::init(emberwick_core::files::Role::Manager);
        let target = Target::parse("vad").unwrap();
        assert_eq!(target, Target::Package("vad"));
        let scans = Scans::new(dir.clone());
        let p = Package::by_id("vad").unwrap();
        let plan = groups::package_plan(p, &scans);
        assert_eq!(plan.iter().map(|p| p.id).collect::<Vec<_>>(), ["vad"]);
        let cancel = AtomicBool::new(false);
        let mut last = 0;
        emberwick_models::download(p, &dir, &[], &cancel, &mut |done, _| last = done).unwrap();
        assert_eq!(p.scan(&dir).state, State::Complete);
        assert_eq!(last, p.total_size());
        let bad = emberwick_models::verify(p, &dir, &cancel, &mut |_, _| {}).unwrap();
        assert!(bad.is_empty(), "{bad:?}");
        let r = groups::row(p, &Config::default(), &Scans::new(dir.clone()));
        assert_eq!(r.state, State::Complete);
    }
}
