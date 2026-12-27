//! The install (and update) itself, in the order that keeps a half-finished run
//! usable: stop, files, shortcut, package (Copilot key, Explorer menu), config,
//! registry, start, models.
//! The models come last, so cancelling a long download leaves a working app.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::HWND;

use emberwick_core::files;
use emberwick_core::app::{
    APP_ID, CLIENT_EXE_NAME, DISPLAY_NAME, MANAGER_EXE_NAME, RUNTIME_REG_KEY, RUNTIME_REG_MANAGER,
    RUNTIME_REG_PATH, RUNTIME_REG_PIPE,
};
use emberwick_core::config::{App, Config, DEFAULT_EXTRA_HOTKEYS, Press, Shortcut};
use emberwick_core::hotkey::Chord;
use emberwick_core::ipc::{self, Command, IpcError};
use emberwick_core::time::LocalTime;
use emberwick_core::{info, tr, warn};
use emberwick_models::{Package, State};
use emberwick_setup::appx::{self, Installed, Plan, Version};
use emberwick_setup::names;
use emberwick_setup::payload::{self, Payload};

use crate::args::{Models, TRUST_CERTIFICATE};
use crate::env::{Env, Layout, RUN_KEY, UNINSTALL_KEY, UNINSTALLER};
use crate::explorer;
use crate::package;
use crate::progress::Progress;
use crate::protocol;
use crate::system::{self, Elevation};

/// The error when the client app is open; `main` maps it to its own exit code.
pub fn client_open_error() -> String {
    tr!(
        "Die App {name} ist geöffnet. Bitte schließe sie und versuche es dann erneut.",
        "The {name} app is open. Please close it and try again.",
        name = DISPLAY_NAME
    )
}

/// The stopping step, shared with the uninstaller.
pub fn stopping_step() -> String {
    tr!(
        "{name} wird beendet …",
        "Closing {name}…",
        name = DISPLAY_NAME
    )
}

/// The daemon refused to quit.
pub fn cannot_stop(e: &IpcError) -> String {
    tr!(
        "{name} lässt sich nicht beenden: {e}",
        "{name} can't be closed: {e}",
        name = DISPLAY_NAME,
        e = e
    )
}

/// Why an unsigned setup cannot set up the Copilot key.
pub const UNSIGNED: emberwick_core::i18n::Text = emberwick_core::i18n::Text::new(
    "Dieses Setup ist eine unsignierte Testversion und enthält das Paket dafür nicht.",
    "This setup is an unsigned test version and does not include the package for it.",
);

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub copilot_key: bool,
    pub autostart: bool,
    pub models: Models,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Copilot {
    /// Not wanted: the extra hotkey is the trigger.
    #[default]
    NotUsed,
    /// Registered, and Settings already send the key to the app.
    Ready,
    /// Registered; the user still has to pick the app in Settings.
    ChooseInSettings,
    /// The user said no to the admin prompt for the certificate.
    TrustDeclined,
    Failed(String),
}

impl Copilot {
    pub fn in_use(&self) -> bool {
        matches!(self, Copilot::Ready | Copilot::ChooseInSettings)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub updated: bool,
    pub copilot: Copilot,
    pub explorer: explorer::Outcome,
    /// The extra hotkey as it is now active, if any.
    pub hotkey: Option<String>,
    /// Problems with the models, in German, for the final page.
    pub model_notes: Vec<String>,
}

/// What an earlier install left in its uninstall entry.
#[derive(Clone, Debug, Default)]
pub struct Previous {
    pub version: Option<String>,
    pub copilot_key: Option<bool>,
}

pub fn previous() -> Option<Previous> {
    let version = system::reg_string(UNINSTALL_KEY, "DisplayVersion")?;
    Some(Previous {
        version: Some(version),
        copilot_key: system::reg_dword(UNINSTALL_KEY, "CopilotKey").map(|v| v != 0),
    })
}

/// Whether the client app or the runtime manager runs from the install folder (its
/// files are locked then, and closing it for the user could lose unsaved settings or
/// a download).
pub fn client_open(layout: &Layout) -> bool {
    system::processes_in(&layout.install_dir).iter().any(|p| {
        p.path.file_name().is_some_and(|n| {
            n.eq_ignore_ascii_case(CLIENT_EXE_NAME) || n.eq_ignore_ascii_case(MANAGER_EXE_NAME)
        })
    })
}

pub fn run(
    env: &Env,
    payload: &Payload,
    req: &Request,
    progress: &Progress,
    owner: Option<HWND>,
) -> Result<Outcome, String> {
    let mut stopped = None;
    let result = steps(env, payload, req, progress, owner, &mut stopped);
    if let Err(e) = &result {
        emberwick_core::error!("Abgebrochen: {e}");
        // Leave the user with a running app rather than none.
        // A program to start again, not a file to open: only whether it is there.
        if let Some(exe) = stopped.filter(|exe: &PathBuf| files::probe(exe).is_some())
            && system::daemon_process().is_none()
        {
            info!(
                "Vorherigen Hintergrundprozess wieder starten: {}",
                exe.display()
            );
            if let Err(e) = system::start(&exe, &[]) {
                warn!("{e}");
            }
        }
    }
    result
}

fn steps(
    env: &Env,
    payload: &Payload,
    req: &Request,
    progress: &Progress,
    owner: Option<HWND>,
    stopped: &mut Option<PathBuf>,
) -> Result<Outcome, String> {
    let l = &env.layout;
    info!(
        "Installation nach {} ({}), Copilot-Taste: {}, Autostart: {}, Modelle: {:?}",
        l.install_dir.display(),
        if env.dry_run { "Probelauf" } else { "echt" },
        req.copilot_key,
        req.autostart,
        req.models
    );
    let mut out = Outcome {
        updated: files::exists(l.daemon_exe()).unwrap_or(false),
        ..Default::default()
    };

    progress.step(&stopping_step());
    *stopped = stop_daemon(env)?;
    ensure_nothing_runs(l)?;

    progress.step(tr!("Dateien werden kopiert …", "Copying files…"));
    copy_files(l, payload, progress)?;

    progress.step(tr!(
        "Startmenü-Eintrag wird angelegt …",
        "Creating the Start menu entry…"
    ));
    system::create_shortcut(
        &l.start_menu_link,
        &l.client_exe(),
        tr!(
            "Verlauf, Einstellungen und Modelle",
            "History, settings and models"
        ),
    )?;
    info!("Verknüpfung: {}", l.start_menu_link.display());
    system::create_shortcut(
        &l.runtime_menu_link,
        &l.manager_exe(),
        tr!(
            "Module, Modelle und Freigaben der KI-Laufzeit",
            "Modules, models and access of the AI runtime"
        ),
    )?;
    info!("Verknüpfung: {}", l.runtime_menu_link.display());

    // The package of this setup also declares the Explorer entry; registered from
    // here, it serves it.
    let carries = emberwick_setup::carries_package(&payload.index);
    let fresh = if req.copilot_key {
        progress.step(tr!(
            "Copilot-Taste wird eingerichtet …",
            "Setting up the Copilot key…"
        ));
        out.copilot = setup_copilot_key(env, payload, owner);
        info!("Copilot-Taste: {:?}", out.copilot);
        carries && out.copilot.in_use()
    } else if carries && certificate_trusted(payload) {
        // Trusted by an earlier install: the package costs no prompt, and Windows 11's
        // menu shows the Explorer entry only for a packaged app.
        match register(env, payload) {
            Ok(_) => true,
            Err(e) => {
                warn!("Paket für den Explorer-Eintrag nicht registriert: {e}");
                false
            }
        }
    } else {
        remove_own_package(env)?;
        false
    };
    // An x64 setup on an ARM64 PC: Explorer (ARM64) cannot load its DLL.
    let fresh = fresh && system::runs_natively();
    out.explorer = explorer::apply(env, &l.daemon_exe(), fresh)?;
    cancel_cleanup(env)?;

    progress.step(tr!(
        "Einstellungen werden gespeichert …",
        "Saving settings…"
    ));
    out.hotkey = write_config(env, req.autostart, out.copilot.in_use())?;
    set_autostart(env, req.autostart)?;
    register_runtime(env)?;
    write_uninstall_entry(env, payload, out.copilot.in_use())?;

    progress.step(&tr!(
        "{name} wird gestartet …",
        "Starting {name}…",
        name = DISPLAY_NAME
    ));
    let daemon = l.daemon_exe();
    env.change(
        &format!("Hintergrundprozess starten: {}", daemon.display()),
        || system::start(&daemon, &[]),
    )?;

    out.model_notes = fetch_models(env, req.models, progress);
    info!("Fertig: {out:?}");
    Ok(out)
}

/// Returns the program of the daemon it stopped.
fn stop_daemon(env: &Env) -> Result<Option<PathBuf>, String> {
    let Some(d) = system::daemon_process() else {
        return Ok(None);
    };
    // A daemon from anywhere (also a dev build) holds the single-instance mutex,
    // so the installed one could not start next to it.
    env.change(
        &format!(
            "Laufenden Hintergrundprozess beenden (PID {}, {})",
            d.pid,
            d.path.display()
        ),
        || {
            match ipc::send_to_daemon(Command::Quit) {
                Ok(()) | Err(IpcError::NotRunning) => {}
                Err(e) => return Err(cannot_stop(&e)),
            }
            if system::wait_for_exit(d.pid, Duration::from_secs(10)) {
                Ok(Some(d.path.clone()))
            } else {
                Err(tr!(
                    "{name} reagiert nicht (ist noch die Bildschirmsuche oder der Assistent offen?). Bitte schließen und erneut versuchen.",
                    "{name} isn't responding (is screen search or the assistant still open?). Please close it and try again.",
                    name = DISPLAY_NAME
                ))
            }
        },
    )
}

/// Workers end with the daemon; the client app must be closed by the user.
pub fn ensure_nothing_runs(l: &Layout) -> Result<(), String> {
    if client_open(l) {
        return Err(client_open_error());
    }
    let left = system::wait_until_none_in(&l.install_dir, Duration::from_secs(5));
    match left.first() {
        None => Ok(()),
        Some(p) => Err(tr!(
            "{path} läuft noch (PID {pid}). Bitte beenden und erneut versuchen.",
            "{path} is still running (PID {pid}). Please close it and try again.",
            path = p.path.display(),
            pid = p.pid
        )),
    }
}

fn copy_files(l: &Layout, payload: &Payload, progress: &Progress) -> Result<(), String> {
    let total = payload.index.size_of(names::APP_PREFIX);
    let mut done = 0;
    for e in payload
        .index
        .entries
        .iter()
        .filter(|e| e.name.starts_with(names::APP_PREFIX))
    {
        let rel = &e.name[names::APP_PREFIX.len()..];
        // Names from the package: joined so that none can leave the program folder.
        let dest = files::safe_join(&l.install_dir, rel).map_err(|err| format!("{rel}: {err}"))?;
        payload
            .extract(&e.name, &dest, &mut |n| progress.progress(done + n, total))
            .map_err(|err| format!("{rel}: {err}"))?;
        done += e.size;
    }
    info!(
        "{} Dateien ({} KB) nach {}",
        payload.index.entries.len(),
        total / 1024,
        l.install_dir.display()
    );

    // The setup without its payload stays behind as the uninstaller.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let dest = l.install_dir.join(UNINSTALLER);
    if !appx::same_path(&me, &dest) {
        let bytes = files::read(&me).map_err(|e| format!("{}: {e}", me.display()))?;
        let stub = payload::stub_of(&bytes).ok_or("Setup-Programm nicht lesbar")?;
        let tmp = payload::with_suffix(&dest, ".new");
        files::write(&tmp, stub).map_err(|e| format!("{UNINSTALLER}: {e}"))?;
        payload::replace_file(&tmp, &dest).map_err(|e| format!("{UNINSTALLER}: {e}"))?;
    }
    remove_leftovers(&l.install_dir);
    Ok(())
}

/// `.old` files of programs that were still running at the last update.
fn remove_leftovers(dir: &Path) {
    let Ok(entries) = files::list_dir(dir) else {
        return;
    };
    for entry in entries {
        if entry.kind == files::Kind::File
            && entry
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("old"))
        {
            let _ = files::delete_file(&entry.path);
        }
    }
}

fn setup_copilot_key(env: &Env, payload: &Payload, owner: Option<HWND>) -> Copilot {
    if !emberwick_setup::carries_package(&payload.index) {
        return keep_registered_package(env);
    }
    match trust(env, payload, owner) {
        Ok(true) => {}
        Ok(false) => return Copilot::TrustDeclined,
        Err(e) => return Copilot::Failed(e),
    }
    match register(env, payload) {
        Ok(Some(family)) => key_state(&family),
        // Dry run without a registered package: the family it would get.
        Ok(None) => key_state(&appx::family_name(
            emberwick_core::app::PACKAGE_NAME,
            emberwick_core::app::PACKAGE_PUBLISHER,
        )),
        Err(e) => Copilot::Failed(e),
    }
}

/// Whether the machine trusts the package certificate already (no prompt needed).
fn certificate_trusted(payload: &Payload) -> bool {
    let trusted = payload
        .read(names::CERTIFICATE)
        .map_err(|e| e.to_string())
        .and_then(|der| system::certificate_trusted(&der));
    match trusted {
        Ok(t) => t,
        Err(e) => {
            warn!("Zertifikatsprüfung: {e}");
            false
        }
    }
}

/// An uninstall left the Explorer DLL to be deleted at the next sign-in; installed
/// again before that, the new one stays.
fn cancel_cleanup(env: &Env) -> Result<(), String> {
    let name = crate::uninstall::cleanup_name();
    if system::reg_string(system::RUN_ONCE_KEY, &name).is_none() {
        return Ok(());
    }
    env.change(
        &format!("Aufräumen bei der Anmeldung abbrechen: HKCU\\{} {name}", system::RUN_ONCE_KEY),
        || system::delete_reg_value(system::RUN_ONCE_KEY, &name),
    )
}

fn key_state(family: &str) -> Copilot {
    let aumid = appx::app_user_model_id(family);
    if system::copilot_key_opens(&aumid) {
        Copilot::Ready
    } else {
        info!("Copilot-Taste öffnet noch nicht {aumid}: Auswahl in den Einstellungen nötig");
        Copilot::ChooseInSettings
    }
}

/// An unsigned setup brings no package. One that an earlier signed install
/// registered for this folder keeps serving the new programs (the identity in
/// `emberwick.exe` names package and publisher, not a version), so it stays.
fn keep_registered_package(env: &Env) -> Copilot {
    match package::find() {
        Ok(Some(i)) if is_ours(&i, &env.layout) => {
            info!(
                "Unsigniertes Setup: Paket {} bleibt registriert",
                i.full_name
            );
            key_state(&i.family_name)
        }
        Ok(_) => Copilot::Failed(UNSIGNED.get().into()),
        Err(e) => Copilot::Failed(e),
    }
}

/// Registered for the install folder, not for a development build elsewhere.
fn is_ours(package: &Installed, l: &Layout) -> bool {
    package
        .external
        .as_deref()
        .is_some_and(|e| system::is_inside(Path::new(e), &l.install_dir))
}

/// Makes the machine trust the package certificate. Ok(false): the user
/// declined the admin prompt.
fn trust(env: &Env, payload: &Payload, owner: Option<HWND>) -> Result<bool, String> {
    let der = payload
        .read(names::CERTIFICATE)
        .map_err(|e| e.to_string())?;
    match system::certificate_trusted(&der) {
        Ok(true) => {
            info!("Zertifikat ist auf diesem Rechner bereits vertrauenswürdig");
            return Ok(true);
        }
        Ok(false) => {}
        Err(e) => warn!("Zertifikatsprüfung: {e}"),
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let result = env.change(
        &format!(
            "Zertifikat nach LocalMachine\\TrustedPeople eintragen: {} {TRUST_CERTIFICATE} mit Administratorrechten (UAC)",
            me.display()
        ),
        || Ok(Some(system::run_elevated(&me, TRUST_CERTIFICATE, owner))),
    )?;
    match result {
        None | Some(Elevation::Done(0)) => Ok(true),
        Some(Elevation::Declined) => {
            info!("Administratorrechte abgelehnt");
            Ok(false)
        }
        Some(Elevation::Done(code)) => Err(tr!(
            "Das Zertifikat konnte nicht eingetragen werden (Code {code}).",
            "Couldn't add the certificate (code {code}).",
            code = code
        )),
        Some(Elevation::Failed(e)) => Err(e),
    }
}

/// Registers or updates the package. Returns its family name once registered.
fn register(env: &Env, payload: &Payload) -> Result<Option<String>, String> {
    let l = &env.layout;
    let version = payload
        .index
        .meta(names::META_PACKAGE_VERSION)
        .ok_or("Paketversion fehlt im Setup")
        .and_then(|v| Version::parse(v).map_err(|_| "Paketversion im Setup ungültig"))?;
    let installed = package::find()?;
    let plan = appx::plan(installed.as_ref(), version, &l.install_dir);
    info!(
        "Paket: installiert {:?}, im Setup {version}, Ordner {} → {plan:?}",
        installed
            .as_ref()
            .map(|i| (i.version.to_string(), i.external.clone(), i.dev_mode)),
        l.install_dir.display()
    );
    if plan == Plan::Keep {
        return Ok(installed.map(|i| i.family_name));
    }

    let _scratch = files::grant_dir(&l.scratch, files::setup_scratch_perms())
        .map_err(|e| format!("{}: {e}", l.scratch.display()))?;
    let msix = l.scratch.join("Emberwick.msix");
    payload
        .extract(names::MSIX, &msix, &mut |_| {})
        .map_err(|e| e.to_string())?;
    let what = format!(
        "Paket {} {version} registrieren ({plan:?}), Programmordner {}",
        emberwick_core::app::PACKAGE_NAME,
        l.install_dir.display()
    );
    // Windows reads the package itself; it gets only a file this process may read.
    files::check(files::Op::Read, &msix).map_err(|e| e.to_string())?;
    let result = env.change(&what, || {
        if plan == Plan::Reinstall
            && let Some(i) = &installed
        {
            package::remove(&i.full_name)?;
        }
        match (
            package::register(&msix, &l.install_dir, plan == Plan::Downgrade),
            &installed,
        ) {
            // Like register-signed.ps1: an update Windows refuses (for example a
            // move to another folder) works as remove and register.
            (Err(e), Some(i)) if matches!(plan, Plan::Update | Plan::Downgrade) => {
                warn!("Aktualisieren abgelehnt ({e}), neu registrieren");
                package::remove(&i.full_name)?;
                package::register(&msix, &l.install_dir, false)
            }
            (result, _) => result,
        }
    });
    if let Err(e) = files::remove_owned_dir(&l.scratch, files::TreeOptions::default()) {
        warn!("{}: {e}", l.scratch.display());
    }
    result?;
    if env.dry_run {
        return Ok(installed.map(|i| i.family_name));
    }
    Ok(package::find()?.map(|i| i.family_name))
}

/// Without the Copilot key and without a trusted certificate, a package this install
/// registered earlier goes; one that points elsewhere (a development registration)
/// stays.
fn remove_own_package(env: &Env) -> Result<(), String> {
    let Some(i) = package::find()? else {
        return Ok(());
    };
    if !is_ours(&i, &env.layout) {
        info!(
            "Paket {} zeigt auf {:?}, nicht auf den Programmordner: bleibt",
            i.full_name, i.external
        );
        return Ok(());
    }
    env.change(&format!("Paket {} entfernen", i.full_name), || {
        package::remove(&i.full_name)
    })
}

/// First of `candidates` that is valid and free.
pub fn choose_hotkey(candidates: &[&str], is_free: impl Fn(&Chord) -> bool) -> Option<String> {
    candidates
        .iter()
        .filter_map(|c| Chord::parse(c).ok())
        .find(|c| is_free(c))
        .map(|c| c.to_string())
}

/// Puts the trigger into the shortcuts of assistant and screen search. With the Copilot
/// key: the defaults (hold for the assistant, tap for the screen search) if no app has it
/// yet. Without: the Copilot key goes, and if neither app has a combination left, `free`
/// gives one for both, split the same way. Combinations the user chose earlier stay.
pub fn apply_trigger(c: &mut Config, copilot: bool, free: impl FnOnce() -> Option<String>) {
    let main = [(App::Assistant, Press::Hold), (App::Circle, Press::Tap)];
    if copilot {
        if !App::ALL.iter().any(|a| c.shortcuts(*a).iter().any(Shortcut::is_copilot)) {
            for (app, press) in main {
                c.shortcuts_mut(app).insert(0, Shortcut::copilot(press));
            }
        }
        return;
    }
    for app in App::ALL {
        c.shortcuts_mut(app).retain(|s| !s.is_copilot());
    }
    let has_chord = main
        .iter()
        .any(|(app, _)| c.shortcuts(*app).iter().any(|s| !s.keys.trim().is_empty()));
    if has_chord {
        return;
    }
    match free() {
        Some(chord) => {
            info!("Tastenkürzel statt Copilot-Taste: {chord}");
            for (app, press) in main {
                c.shortcuts_mut(app).push(Shortcut::new(&chord, press));
            }
        }
        None => warn!("Alle vorgeschlagenen Tastenkürzel sind belegt"),
    }
}

/// The combination that opens the assistant or the screen search, if any.
pub fn main_chord(c: &Config) -> Option<String> {
    [App::Assistant, App::Circle]
        .into_iter()
        .filter(|a| c.enabled(*a))
        .flat_map(|a| c.shortcuts(a))
        .find(|s| !s.is_copilot() && Chord::parse(s.keys.trim()).is_ok())
        .map(|s| s.keys.trim().to_string())
}

/// Writes autostart and the trigger into the config; returns the combination that opens
/// assistant or screen search, if one does.
fn write_config(env: &Env, autostart: bool, copilot: bool) -> Result<Option<String>, String> {
    let loaded = Config::load_from(&env.config_source);
    for p in &loaded.problems {
        warn!("Einstellungen: {p}");
    }
    let mut c = loaded.config;
    c.general.autostart = autostart;
    apply_trigger(&mut c, copilot, || {
        choose_hotkey(DEFAULT_EXTRA_HOTKEYS, system::hotkey_is_free)
            .and_then(|shown| Chord::parse(&shown).ok())
            .map(|chord| chord.canonical())
    });
    let path = env.layout.config_file();
    c.save_to(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    info!("Einstellungen geschrieben: {}", path.display());
    Ok(main_chord(&c))
}

fn set_autostart(env: &Env, on: bool) -> Result<(), String> {
    // Same value the daemon writes itself (daemon/autostart.rs), so it leaves it alone.
    let value = format!("\"{}\"", env.layout.daemon_exe().display());
    if on {
        env.change(
            &format!("Autostart: HKCU\\{RUN_KEY} {APP_ID} = {value}"),
            || system::set_reg_string(RUN_KEY, APP_ID, &value),
        )
    } else {
        env.change(
            &format!("Autostart entfernen: HKCU\\{RUN_KEY} {APP_ID}"),
            || system::delete_reg_value(RUN_KEY, APP_ID),
        )
    }
}

/// Tells clients of the local AI runtime how to start it: the program in `Path`
/// (`emberwick-runtime.exe --runtime`) or, for clients that may not start programs, the
/// link `emberwick-runtime:`. `Pipe` says where to connect, for clients that would
/// rather read the name than compute it.
fn register_runtime(env: &Env) -> Result<(), String> {
    let program = env.layout.runtime_exe();
    let exe = program.display().to_string();
    env.change(
        &format!("KI-Laufzeit: HKCU\\{RUNTIME_REG_KEY} {RUNTIME_REG_PATH} = {exe}"),
        || system::set_reg_string(RUNTIME_REG_KEY, RUNTIME_REG_PATH, &exe),
    )?;
    protocol::apply(env, &program)?;
    let account = emberwick_core::paths::runtime_account();
    let pipe = emberwick_core::paths::user_runtime_pipe(account.as_deref());
    env.change(
        &format!("KI-Laufzeit: HKCU\\{RUNTIME_REG_KEY} {RUNTIME_REG_PIPE} = {pipe}"),
        || system::set_reg_string(RUNTIME_REG_KEY, RUNTIME_REG_PIPE, &pipe),
    )?;
    // The program the runtime starts to ask the user, and the only one it lets answer.
    let manager = env.layout.manager_exe().display().to_string();
    env.change(
        &format!("KI-Laufzeit: HKCU\\{RUNTIME_REG_KEY} {RUNTIME_REG_MANAGER} = {manager}"),
        || system::set_reg_string(RUNTIME_REG_KEY, RUNTIME_REG_MANAGER, &manager),
    )
}

enum Value {
    Text(String),
    Number(u32),
}

fn write_uninstall_entry(env: &Env, payload: &Payload, copilot: bool) -> Result<(), String> {
    let dir = &env.layout.install_dir;
    let uninstaller = dir.join(UNINSTALLER);
    let version = payload
        .index
        .meta(names::META_APP_VERSION)
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    let t = LocalTime::now();
    let values = [
        ("DisplayName", Value::Text(DISPLAY_NAME.into())),
        ("DisplayVersion", Value::Text(version.into())),
        ("Publisher", Value::Text(DISPLAY_NAME.into())),
        (
            "DisplayIcon",
            Value::Text(format!("{},0", env.layout.client_exe().display())),
        ),
        ("InstallLocation", Value::Text(dir.display().to_string())),
        (
            "UninstallString",
            Value::Text(format!("\"{}\" --uninstall", uninstaller.display())),
        ),
        (
            "QuietUninstallString",
            Value::Text(format!(
                "\"{}\" --uninstall --silent",
                uninstaller.display()
            )),
        ),
        (
            "InstallDate",
            Value::Text(format!("{:04}{:02}{:02}", t.year, t.month, t.day)),
        ),
        (
            "EstimatedSize",
            Value::Number((payload.index.size_of(names::APP_PREFIX) / 1024) as u32),
        ),
        ("NoModify", Value::Number(1)),
        ("NoRepair", Value::Number(1)),
        // Remembered for updates, which do not ask again.
        ("CopilotKey", Value::Number(copilot as u32)),
    ];
    for (name, value) in &values {
        let shown = match value {
            Value::Text(s) => s.clone(),
            Value::Number(n) => n.to_string(),
        };
        env.change(
            &format!("Deinstallationseintrag HKCU\\{UNINSTALL_KEY} {name} = {shown}"),
            || match value {
                Value::Text(s) => system::set_reg_string(UNINSTALL_KEY, name, s),
                Value::Number(n) => system::set_reg_dword(UNINSTALL_KEY, name, *n),
            },
        )?;
    }
    Ok(())
}

/// Checks the chosen models and downloads what is missing or broken. Returns
/// notes for what is still missing afterwards.
fn fetch_models(env: &Env, choice: Models, progress: &Progress) -> Vec<String> {
    let dir = &env.layout.models_dir;
    let mut notes = Vec::new();
    for id in choice.packages() {
        let Some(pkg) = Package::by_id(id) else {
            continue;
        };
        if progress.cancelled() {
            notes.push(tr!(
                "{name}: abgebrochen",
                "{name}: cancelled",
                name = pkg.name
            ));
            continue;
        }
        let mut force = Vec::new();
        if pkg.scan(dir).state == State::Complete {
            progress.download(&tr!(
                "{name} wird geprüft …",
                "Checking {name}…",
                name = pkg.name
            ));
            match emberwick_models::verify(pkg, dir, &progress.cancel, &mut |d, t| {
                progress.progress(d, t)
            }) {
                Ok(bad) if bad.is_empty() => {
                    info!("{}: vorhanden und geprüft ({})", pkg.name, dir.display());
                    continue;
                }
                Ok(bad) => {
                    warn!("{}: Prüfsumme falsch bei {bad:?}", pkg.name);
                    force = bad;
                }
                Err(e) => {
                    notes.push(format!("{}: {e}", pkg.name));
                    continue;
                }
            }
        }
        let incomplete = pkg.incomplete_files(dir);
        let missing: u64 = pkg
            .files
            .iter()
            .filter(|f| {
                incomplete.iter().any(|i| i.rel == f.rel)
                    || force
                        .iter()
                        .any(|n| f.rel.rsplit('/').next() == Some(n.as_str()))
            })
            .map(|f| f.size)
            .sum();
        if env.models_read_only {
            info!(
                "Probelauf, nicht geladen: {} ({}) nach {}",
                pkg.name,
                emberwick_models::human_size(missing),
                dir.display()
            );
            continue;
        }
        progress.download(&tr!(
            "{name} wird geladen ({size}) …",
            "Downloading {name} ({size})…",
            name = pkg.name,
            size = emberwick_models::human_size(missing)
        ));
        match emberwick_models::download(pkg, dir, &force, &progress.cancel, &mut |d, t| {
            progress.progress(d, t)
        }) {
            Ok(()) => info!("{}: geladen", pkg.name),
            Err(e) => {
                warn!("{}: {e}", pkg.name);
                notes.push(format!("{}: {e}", pkg.name));
            }
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_default_skips_taken_and_invalid_chords() {
        let all_free = |_: &Chord| true;
        assert_eq!(
            choose_hotkey(DEFAULT_EXTRA_HOTKEYS, all_free).as_deref(),
            Some("Strg+Alt+Leertaste")
        );
        let first_taken = |c: &Chord| c.to_string() != "Strg+Alt+Leertaste";
        assert_eq!(
            choose_hotkey(DEFAULT_EXTRA_HOTKEYS, first_taken).as_deref(),
            Some("Strg+Alt+Umschalt+Leertaste")
        );
        assert_eq!(
            choose_hotkey(&["Hyper+X", "Strg+Alt+C"], all_free).as_deref(),
            Some("Strg+Alt+C")
        );
        assert_eq!(choose_hotkey(DEFAULT_EXTRA_HOTKEYS, |_| false), None);
    }

    #[test]
    fn the_trigger_lands_in_the_apps_shortcuts() {
        let hold = |k: &str| Shortcut::new(k, Press::Hold);
        let tap = |k: &str| Shortcut::new(k, Press::Tap);
        // Without a Copilot key: one free combination, held for the assistant.
        let mut c = Config::default();
        apply_trigger(&mut c, false, || Some("Strg+Alt+Leertaste".into()));
        assert_eq!(c.assistant.shortcuts, [hold("Strg+Alt+Leertaste")]);
        assert_eq!(c.circle.shortcuts, [tap("Strg+Alt+Leertaste")]);
        assert_eq!(main_chord(&c).as_deref(), Some("Strg+Alt+Leertaste"));
        // A combination chosen earlier stays, and none is added.
        let mut again = c.clone();
        apply_trigger(&mut again, false, || panic!("not asked"));
        assert_eq!(again, c);
        // With the key: the defaults come back first, the combinations stay behind them.
        apply_trigger(&mut c, true, || None);
        assert_eq!(c.assistant.shortcuts, [Shortcut::copilot(Press::Hold), hold("Strg+Alt+Leertaste")]);
        assert_eq!(c.circle.shortcuts[0], Shortcut::copilot(Press::Tap));
        // A Copilot key the user moved elsewhere is not doubled.
        let mut moved = Config::default();
        moved.circle.shortcuts.clear();
        apply_trigger(&mut moved, true, || None);
        assert!(moved.circle.shortcuts.is_empty());
        // Nothing free: no shortcut, no panic.
        let mut none = Config::default();
        apply_trigger(&mut none, false, || None);
        assert!(none.assistant.shortcuts.is_empty() && main_chord(&none).is_none());
        assert_eq!(none.launcher.shortcuts, Config::default().launcher.shortcuts);
    }

    #[test]
    fn copilot_outcomes_tell_whether_the_key_is_used() {
        assert!(Copilot::Ready.in_use() && Copilot::ChooseInSettings.in_use());
        assert!(!Copilot::TrustDeclined.in_use() && !Copilot::NotUsed.in_use());
        assert!(!Copilot::Failed("x".into()).in_use());
    }
}
