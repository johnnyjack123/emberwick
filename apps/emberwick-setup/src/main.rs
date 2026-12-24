//! `emberwick-setup.exe`: installs, updates and removes the app for the current user.
//! See `args.rs` for the command line and `install.rs` for what it changes.

#![windows_subsystem = "windows"]

mod args;
mod copilot;
mod dialog;
mod env;
mod explorer;
mod install;
mod package;
mod progress;
mod protocol;
mod system;
mod ui;
mod uninstall;

use std::path::Path;

use emberwick_core::app::{APP_ID, DISPLAY_NAME};
use emberwick_core::config::Config;
use emberwick_core::files::{self, Role, SetupPaths};
use emberwick_core::{error, info, tr};
use emberwick_setup::names;
use emberwick_setup::payload::Payload;

use crate::args::{Args, Mode, Models};
use crate::env::{Env, UNINSTALLER};
use crate::install::{Copilot, Request};
use crate::progress::Progress;

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    // The settings of an earlier install, else the Windows language. Read before
    // anything is shown, also in a dry run (it only reads); the roots come later,
    // so the file gets a grant of its own for this.
    {
        let file = emberwick_core::paths::config_file();
        let _read = files::grant_read(&file);
        emberwick_core::i18n::init(&Config::load_from(&file).config);
    }
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            ui::error(tr!("Ungültiger Aufruf", "Invalid command line"), &e, None);
            return 2;
        }
    };
    if args.mode == Mode::TrustCertificate {
        return trust_certificate();
    }

    let me = std::env::current_exe().unwrap_or_default();
    let opened = {
        // Before the roots: the program's own file, for this one read.
        let _read = files::grant_read(&me);
        Payload::open(&me)
    };
    let payload = match opened {
        Ok(p) => p,
        Err(e) => {
            fail(
                &args,
                tr!("Setup beschädigt", "Setup is damaged"),
                &format!("{}: {e}", me.display()),
            );
            return 1;
        }
    };
    let mut mode = args.mode;
    if mode == Mode::Install && payload.is_none() {
        let is_uninstaller = me
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(UNINSTALLER));
        if !is_uninstaller {
            fail(
                &args,
                tr!("Keine Installationsdaten", "No installation data"),
                tr!(
                    "Diese Datei enthält kein Programm zum Installieren.",
                    "This file doesn't contain a program to install."
                ),
            );
            return 1;
        }
        mode = Mode::Uninstall;
    }

    let env = match &args.target {
        Some(target) => {
            if let Err(e) = files::create_owned_dir(target) {
                fail(
                    &args,
                    tr!("Zielordner fehlt", "Target folder missing"),
                    &format!("{}: {e}", target.display()),
                );
                return 1;
            }
            Env::dry_run(target, args.models_dir.as_deref())
        }
        None => Env::real(),
    };
    files::init(Role::Setup(Box::new(setup_paths(&env, &me, mode == Mode::Install))));
    info!(
        "{} {} ({:?}, {}): {:?}",
        me.display(),
        env!("CARGO_PKG_VERSION"),
        mode,
        if env.dry_run { "Probelauf" } else { "echt" },
        args
    );

    // Two setups at once would fight over the same files.
    let _single = match system::single_instance(&format!("Local\\{APP_ID}.Setup")) {
        Some(h) => h,
        None => {
            fail(
                &args,
                tr!("Setup läuft bereits", "Setup is already running"),
                &tr!(
                    "Ein anderes Setup von {name} ist noch offen.",
                    "Another {name} setup is still open.",
                    name = DISPLAY_NAME
                ),
            );
            return 1;
        }
    };
    // Folders an earlier version created may carry ownership markers of fsguard 0.1.0, which
    // the current one does not accept: neither the uninstall nor deleting a model package
    // could remove them. Once upgraded they stay valid.
    files::upgrade_own_markers();

    match (mode, payload) {
        (Mode::Install, Some(payload)) if args.silent => silent_install(env, &payload, &args),
        (Mode::Install, Some(payload)) => {
            system::com_init();
            let client = env.layout.client_exe();
            let dry_run = env.dry_run;
            let wizard =
                ui::Wizard::install(env, payload, args.models, args.autostart, args.copilot_key);
            if ui::run(wizard, args.close_after) {
                if dry_run {
                    info!(
                        "Probelauf, nicht ausgeführt: App starten {}",
                        client.display()
                    );
                } else if let Err(e) = system::start(&client, &[]) {
                    error!("{e}");
                }
            }
            0
        }
        (_, _) if args.silent => {
            system::com_init_mta();
            match uninstall::run(&env, args.delete_data, &Progress::default()) {
                Ok(()) => 0,
                Err(e) => {
                    error!("{e}");
                    1
                }
            }
        }
        (_, _) => {
            system::com_init();
            ui::run(
                ui::Wizard::uninstall(env, args.delete_data),
                args.close_after,
            );
            0
        }
    }
}

/// The folders this run may touch; see `files::policy`.
fn setup_paths(env: &Env, me: &Path, installing: bool) -> SetupPaths {
    let l = &env.layout;
    SetupPaths {
        install_dir: l.install_dir.clone(),
        start_menu_link: l.start_menu_link.clone(),
        runtime_menu_link: l.runtime_menu_link.clone(),
        config_dir: l.config_dir.clone(),
        config_source: env.config_source.clone(),
        data_dir: l.data_dir.clone(),
        models_dir: l.models_dir.clone(),
        models_read_only: env.models_read_only,
        logs_dir: l.logs_dir.clone(),
        scratch: l.scratch.clone(),
        own_exe: me.to_path_buf(),
        installing,
    }
}

fn fail(args: &Args, title: &str, text: &str) {
    error!("{title}: {text}");
    if !args.silent {
        ui::error(title, text, args.close_after);
    }
}

fn silent_install(env: Env, payload: &Payload, args: &Args) -> i32 {
    system::com_init_mta();
    let previous = install::previous();
    let autostart = args.autostart.unwrap_or_else(|| {
        !files::is_file(&env.config_source)
            || Config::load_from(&env.config_source)
                .config
                .general
                .autostart
    });
    let req = Request {
        // Updates keep the earlier choice; a first silent install asks nothing.
        copilot_key: args
            .copilot_key
            .or(previous.and_then(|p| p.copilot_key))
            .unwrap_or(false),
        autostart,
        models: args.models.unwrap_or(Models::Ocr),
    };
    // Choosing it on the command line is the consent; the log keeps what it was.
    if let Some(t) = ui::terms(req.models) {
        info!("Nutzungsbedingungen: {} ({})", t.note.de, t.url);
    }
    match install::run(&env, payload, &req, &Progress::default(), None) {
        Ok(out) => {
            if out.copilot == Copilot::ChooseInSettings {
                info!(
                    "Copilot-Taste: {DISPLAY_NAME} noch in den Einstellungen auswählen ({})",
                    system::COPILOT_SETTINGS_URI
                );
            }
            0
        }
        Err(e) => {
            error!("{e}");
            if e == install::client_open_error() {
                3
            } else {
                1
            }
        }
    }
}

/// The elevated helper: trusts the certificate carried in this very file. It
/// takes no path, so an elevated copy cannot be pointed at another certificate.
fn trust_certificate() -> i32 {
    let me = std::env::current_exe().unwrap_or_default();
    files::init(Role::Elevated(me.clone()));
    let der = match read_certificate(&me) {
        Ok(der) => der,
        Err(e) => {
            error!("Zertifikat: {e}");
            return 1;
        }
    };
    if system::certificate_trusted(&der) == Ok(true) {
        info!("Zertifikat war bereits eingetragen");
        return 0;
    }
    match system::trust_certificate(&der) {
        Ok(()) => {
            info!("Zertifikat in LocalMachine\\TrustedPeople eingetragen");
            0
        }
        Err(e) => {
            error!("{e}");
            1
        }
    }
}

fn read_certificate(exe: &Path) -> Result<Vec<u8>, String> {
    Payload::open(exe)
        .map_err(|e| e.to_string())?
        .ok_or("keine Installationsdaten")?
        .read(names::CERTIFICATE)
        .map_err(|e| e.to_string())
}
