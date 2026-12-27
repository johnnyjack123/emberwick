//! The interactive setup: a few task dialog pages for install, update and uninstall.

use std::sync::Arc;
use std::thread::JoinHandle;

use windows::Win32::Foundation::HWND;

use emberwick_core::app::DISPLAY_NAME;
use emberwick_core::config::{App, Config};
use emberwick_core::shortcut::{self, Key};
use emberwick_core::{info, tr, warn};
use emberwick_models::Package;
use emberwick_setup::names;
use emberwick_setup::payload::Payload;

use crate::args::Models;
use crate::copilot;
use crate::dialog::{self, Bar, Dialog, Event, Flow, ID_CANCEL, Icon, Page, Reply};
use crate::env::Env;
use crate::explorer;
use crate::install::{self, Copilot, Outcome, Request};
use crate::progress::Progress;
use crate::system;
use crate::uninstall;

const B_INSTALL: i32 = 100;
const B_NO_KEY: i32 = 110;
const B_USE_KEY: i32 = 120;
const B_HOTKEY: i32 = 121;
const B_SETTINGS: i32 = 140;
const B_OPEN_APP: i32 = 141;
const B_REMOVE: i32 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Start,
    Detect,
    Found,
    CloseApp,
    Working,
    Finished,
}

enum Done {
    Installed(Outcome),
    Removed,
}

pub struct Wizard {
    kind: Kind,
    env: Arc<Env>,
    payload: Option<Arc<Payload>>,
    stage: Stage,
    /// Earlier install's version, if this is an update.
    previous: Option<String>,
    /// Only from `--models`: the dialog asks nothing about models.
    models: Models,
    autostart: bool,
    copilot: Option<bool>,
    delete_data: bool,
    progress: Arc<Progress>,
    worker: Option<JoinHandle<Result<Done, String>>>,
    /// What the progress page shows right now, to skip redundant updates.
    shown: (String, bool, u32, bool),
    /// The user wants the app started when the dialog closes.
    pub open_app: bool,
}

impl Wizard {
    pub fn install(
        env: Env,
        payload: Payload,
        models: Option<Models>,
        autostart: Option<bool>,
        copilot: Option<bool>,
    ) -> Wizard {
        let previous = install::previous();
        let config = Config::load_from(&env.config_source).config;
        let models = models.unwrap_or(Models::None);
        let autostart = autostart.unwrap_or(if emberwick_core::files::is_file(&env.config_source) {
            config.general.autostart
        } else {
            true
        });
        // Without the package there is nothing to ask: the hotkey it is. An earlier
        // choice still counts, its registered package stays (see install.rs).
        let unsigned = (!emberwick_setup::carries_package(&payload.index)).then_some(false);
        Wizard {
            kind: Kind::Install,
            copilot: copilot
                .or(previous.as_ref().and_then(|p| p.copilot_key))
                .or(unsigned),
            previous: previous.and_then(|p| p.version),
            env: Arc::new(env),
            payload: Some(Arc::new(payload)),
            stage: Stage::Start,
            models,
            autostart,
            delete_data: false,
            progress: Arc::default(),
            worker: None,
            shown: Default::default(),
            open_app: false,
        }
    }

    pub fn uninstall(env: Env, delete_data: bool) -> Wizard {
        Wizard {
            kind: Kind::Uninstall,
            env: Arc::new(env),
            payload: None,
            stage: Stage::Start,
            previous: None,
            models: Models::None,
            autostart: false,
            copilot: None,
            delete_data,
            progress: Arc::default(),
            worker: None,
            shown: Default::default(),
            open_app: false,
        }
    }

    pub fn title(&self) -> String {
        match self.kind {
            Kind::Install => tr!("{name} – Installation", "{name} Setup", name = DISPLAY_NAME),
            Kind::Uninstall => tr!(
                "{name} – Deinstallation",
                "Uninstall {name}",
                name = DISPLAY_NAME
            ),
        }
    }

    /// Waits for a running install (the dialog was closed under it).
    pub fn finish(&mut self) {
        copilot::stop();
        if let Some(worker) = self.worker.take() {
            self.progress
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = worker.join();
        }
    }

    fn dry_run_note(&self) -> Option<String> {
        self.env.dry_run.then(|| {
            tr!(
                "Probelauf: Dateien landen nur in {dir}, Änderungen am System werden nur protokolliert.",
                "Dry run: files only go to {dir}; changes to the system are only logged.",
                dir = self.env.layout.logs_dir.display()
            )
        })
    }

    // -- Pages --------------------------------------------------------------

    fn start_page(&self) -> Page {
        match self.kind {
            Kind::Install => self.welcome_page(),
            Kind::Uninstall => self.confirm_uninstall_page(),
        }
    }

    fn welcome_page(&self) -> Page {
        let new_version = self
            .payload
            .as_ref()
            .and_then(|p| p.index.meta(names::META_APP_VERSION).map(str::to_string))
            .unwrap_or_default();
        let (main, intro, button) = match &self.previous {
            Some(old) => (
                tr!("{name} aktualisieren", "Update {name}", name = DISPLAY_NAME),
                tr!(
                    "Version {old} wird durch {new} ersetzt. Einstellungen, Verlauf und Modelle bleiben erhalten. {name} wird dafür kurz beendet.",
                    "Version {old} will be replaced by {new}. Settings, history and models are kept. {name} closes briefly for this.",
                    old = old,
                    new = new_version,
                    name = DISPLAY_NAME
                ),
                tr!("Aktualisieren", "Update"),
            ),
            None => (
                tr!("{name} installieren", "Install {name}", name = DISPLAY_NAME),
                tr!(
                    "{name} {new} wird nur für dich installiert, ohne Administratorrechte, zusammen mit der {runtime}, der lokalen KI-Laufzeit.",
                    "{name} {new} is installed just for you, without administrator rights, together with {runtime}, the local AI runtime.",
                    new = new_version,
                    name = DISPLAY_NAME,
                    runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
                ),
                tr!("Installieren", "Install"),
            ),
        };
        // Models come later, in the runtime's window; the app shows what each feature lacks.
        let intro = if self.models == Models::None && self.previous.is_none() {
            format!(
                "{intro}\n\n{}",
                tr!(
                    "Modelle lädst du später in {runtime} unter „Modelle“; die App zeigt bei jeder Funktion, was fehlt.",
                    "You download models later in {runtime} under \"Models\"; the app shows for each feature what is missing.",
                    runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
                )
            )
        } else {
            intro
        };
        let mut footer = tr!(
            "Programmordner: {dir}",
            "Program folder: {dir}",
            dir = self.env.layout.install_dir.display()
        );
        if self
            .payload
            .as_ref()
            .is_some_and(|p| !emberwick_setup::carries_package(&p.index))
        {
            let note = if self.copilot == Some(true) {
                tr!(
                    "Die Copilot-Taste bleibt, wie sie eingerichtet ist.",
                    "The Copilot key stays as it is set up."
                )
            } else {
                tr!(
                    "Statt der Copilot-Taste richtet sie ein Tastenkürzel ein.",
                    "It sets up a keyboard shortcut instead of the Copilot key."
                )
            };
            footer = format!(
                "{}{note}\n{footer}",
                tr!("Unsignierte Testversion: ", "Unsigned test version: ")
            );
        }
        if let Some(note) = self.dry_run_note() {
            footer = format!("{note}\n{footer}");
        }
        // Models named with `--models` that come with extra terms (EmbeddingGemma):
        // the terms stand next to the button that downloads them.
        if let Some(t) = terms(self.models) {
            footer = format!("{}\n{footer}", terms_link(t));
        }
        Page {
            main,
            content: intro,
            links: true,
            verification: Some((
                tr!(
                    "Beim Anmelden automatisch starten",
                    "Start automatically when I sign in"
                )
                .into(),
                self.autostart,
            )),
            buttons: vec![(B_INSTALL, button.into())],
            default_button: B_INSTALL,
            cancel: true,
            footer: Some(footer),
            ..Default::default()
        }
    }

    fn detect_page(&self) -> Page {
        Page {
            main: tr!(
                "Hat deine Tastatur eine Copilot-Taste?",
                "Does your keyboard have a Copilot key?"
            )
            .into(),
            content: tr!(
                "Dann drück sie jetzt einmal. {name} kann sie übernehmen: {effect}.\n\nSie sitzt meist rechts neben der Leertaste.",
                "Then press it once now. {name} can take it over: {effect}.\n\nIt's usually to the right of the space bar.",
                name = DISPLAY_NAME,
                effect = like_copilot(&self.config())
            ),
            buttons: vec![(
                B_NO_KEY,
                tr!("Keine Copilot-Taste", "No Copilot key").into(),
            )],
            cancel: true,
            bar: Bar::Marquee,
            ..Default::default()
        }
    }

    fn found_page(&self) -> Page {
        let trusted = self
            .payload
            .as_ref()
            .and_then(|p| p.read(names::CERTIFICATE).ok())
            .and_then(|der| system::certificate_trusted(&der).ok())
            .unwrap_or(false);
        let mut content = tr!(
            "Soll die Copilot-Taste {name} öffnen?",
            "Should the Copilot key open {name}?",
            name = DISPLAY_NAME
        );
        if !trusted {
            content.push_str(&tr!(
                "\n\nDafür muss Windows dem Zertifikat der App einmalig vertrauen. Das braucht Administratorrechte, Windows fragt gleich danach. Dann steht auch „{entry}“ direkt im Kontextmenü des Explorers.",
                "\n\nFor this, Windows has to trust the app's certificate once. That needs administrator rights; Windows will ask right after. Then \"{entry}\" also shows directly in Explorer's context menu.",
                entry = emberwick_core::app::explorer_command_title()
            ));
        }
        Page {
            main: tr!("Copilot-Taste erkannt", "Copilot key detected").into(),
            content,
            command_links: true,
            buttons: vec![
                (
                    B_USE_KEY,
                    tr!(
                        "Copilot-Taste verwenden\n{effect}",
                        "Use the Copilot key\n{effect}",
                        effect = capitalize(&like_copilot(&self.config()))
                    ),
                ),
                (
                    B_HOTKEY,
                    tr!(
                        "Lieber ein Tastenkürzel\nZum Beispiel {chord}, in der App änderbar.",
                        "Use a keyboard shortcut instead\nFor example {chord}, changeable in the app.",
                        chord = emberwick_core::hotkey::display("Strg+Alt+Leertaste")
                    ),
                ),
            ],
            shield: if trusted { vec![] } else { vec![B_USE_KEY] },
            cancel: true,
            ..Default::default()
        }
    }

    fn close_app_page(&self) -> Page {
        Page {
            main: tr!("Bitte schließe {name}", "Please close {name}", name = DISPLAY_NAME),
            content: tr!(
                "Die App ist geöffnet und hält Dateien fest, die ersetzt werden. Sobald sie geschlossen ist, geht es von selbst weiter.",
                "The app is open and holds files that need to be replaced. Setup continues on its own once it's closed."
            )
            .into(),
            icon: Icon::Warning,
            cancel: true,
            bar: Bar::Marquee,
            ..Default::default()
        }
    }

    fn working_page(&self) -> Page {
        let main = match (self.kind, &self.previous) {
            (Kind::Uninstall, _) => tr!(
                "{name} wird deinstalliert …",
                "Uninstalling {name}…",
                name = DISPLAY_NAME
            ),
            (Kind::Install, Some(_)) => tr!(
                "{name} wird aktualisiert …",
                "Updating {name}…",
                name = DISPLAY_NAME
            ),
            (Kind::Install, None) => tr!(
                "{name} wird installiert …",
                "Installing {name}…",
                name = DISPLAY_NAME
            ),
        };
        Page {
            main,
            content: " ".into(),
            bar: Bar::Marquee,
            cancel: true,
            footer: self.dry_run_note(),
            ..Default::default()
        }
    }

    fn confirm_uninstall_page(&self) -> Page {
        Page {
            main: tr!("{name} deinstallieren?", "Uninstall {name}?", name = DISPLAY_NAME),
            content: tr!(
                "Entfernt werden das Programm, der Startmenü- und der Explorer-Eintrag, der Autostart und die Registrierung für die Copilot-Taste.",
                "This removes the program, the Start menu and Explorer entries, autostart and the registration for the Copilot key."
            )
            .into(),
            verification: Some((
                tr!(
                    "Auch Verlauf, Einstellungen, Modelle und den API-Schlüssel löschen",
                    "Also delete history, settings, models and the API key"
                )
                .into(),
                self.delete_data,
            )),
            buttons: vec![(B_REMOVE, tr!("Deinstallieren", "Uninstall").into())],
            default_button: ID_CANCEL,
            cancel: true,
            footer: self.dry_run_note(),
            ..Default::default()
        }
    }

    fn finished_page(&self, done: Done) -> Page {
        let log = log_line();
        match done {
            Done::Removed => {
                let mut content = tr!(
                    "{name} wurde entfernt.",
                    "{name} was removed.",
                    name = DISPLAY_NAME
                );
                if !self.delete_data {
                    content.push_str(&tr!(
                        "\n\nVerlauf, Einstellungen und Modelle liegen weiter in {data} und {config}.",
                        "\n\nHistory, settings and models remain in {data} and {config}.",
                        data = self.env.layout.data_dir.display(),
                        config = self.env.layout.config_dir.display()
                    ));
                }
                Page {
                    main: tr!("Deinstallation abgeschlossen", "Uninstall complete").into(),
                    content,
                    expanded: log,
                    close: true,
                    footer: self.dry_run_note(),
                    ..Default::default()
                }
            }
            Done::Installed(out) => {
                let mut lines = Vec::new();
                let config = self.config_after();
                match &out.copilot {
                    Copilot::Ready => lines.push(tr!(
                        "Die Copilot-Taste gehört jetzt {name}: {effect}.",
                        "{name} now uses the Copilot key: {effect}.",
                        name = DISPLAY_NAME,
                        effect = like_copilot(&config)
                    )),
                    // The quoted names are Windows' own labels in the Settings app.
                    Copilot::ChooseInSettings => lines.push(tr!(
                        "Ein Schritt fehlt noch: Wähle in den Einstellungen unter „Copilot-Taste auf der Tastatur anpassen“ die App {name} aus.",
                        "One step is left: in Settings, under \"Customize Copilot key on keyboard\", choose {name}.",
                        name = DISPLAY_NAME
                    )),
                    Copilot::TrustDeclined => lines.push(
                        tr!(
                            "Ohne Administratorrechte kann die App die Copilot-Taste nicht übernehmen.",
                            "Without administrator rights, the app can't take over the Copilot key."
                        )
                        .into(),
                    ),
                    Copilot::Failed(e) => lines.push(tr!(
                        "Die Copilot-Taste ließ sich nicht einrichten: {e}",
                        "Couldn't set up the Copilot key: {e}",
                        e = e
                    )),
                    Copilot::NotUsed => {}
                }
                if let Some(chord) = &out.hotkey {
                    lines.push(tr!(
                        "Dein Tastenkürzel ist {chord}: {effect}. Ändern kannst du es in der App, auf der Seite der jeweiligen App.",
                        "Your shortcut is {chord}: {effect}. You can change it in the app, on each app's page.",
                        chord = emberwick_core::hotkey::display(chord),
                        effect = hotkey_effect(&config, chord)
                    ));
                }
                if out.explorer.new {
                    let entry = emberwick_core::app::explorer_command_title();
                    // The quoted name is Windows' own label for the classic menu.
                    lines.push(match out.explorer.entry {
                        explorer::Entry::Modern => tr!(
                            "Neu im Explorer: Rechtsklick auf einen Ordner, dann „{entry}“.",
                            "New in Explorer: right-click a folder, then \"{entry}\".",
                            entry = entry
                        ),
                        explorer::Entry::Classic => tr!(
                            "Neu im Explorer: Rechtsklick auf einen Ordner, „Weitere Optionen anzeigen“, dann „{entry}“.",
                            "New in Explorer: right-click a folder, \"Show more options\", then \"{entry}\".",
                            entry = entry
                        ),
                    });
                }
                if self.models == Models::None {
                    lines.push(
                        tr!(
                            "Die Modelle lädst du in {runtime} unter „Modelle“.",
                            "You download the models in {runtime} under \"Models\".",
                            runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
                        ),
                    );
                }
                for note in &out.model_notes {
                    lines.push(tr!(
                        "Modell fehlt noch – {note}",
                        "Model still missing – {note}",
                        note = note
                    ));
                }
                let choose = out.copilot == Copilot::ChooseInSettings;
                let mut buttons = Vec::new();
                if choose {
                    buttons.push((
                        B_SETTINGS,
                        tr!("Einstellungen öffnen", "Open Settings").to_string(),
                    ));
                }
                buttons.push((B_OPEN_APP, tr!("App öffnen", "Open app").to_string()));
                Page {
                    main: if out.updated {
                        tr!(
                            "{name} ist aktualisiert",
                            "{name} is updated",
                            name = DISPLAY_NAME
                        )
                    } else {
                        tr!(
                            "{name} ist installiert",
                            "{name} is installed",
                            name = DISPLAY_NAME
                        )
                    },
                    content: lines.join("\n\n"),
                    buttons,
                    default_button: if choose { B_SETTINGS } else { B_OPEN_APP },
                    close: true,
                    expanded: log,
                    footer: self.dry_run_note(),
                    icon: if out.model_notes.is_empty()
                        && !matches!(out.copilot, Copilot::Failed(_))
                    {
                        Icon::App
                    } else {
                        Icon::Warning
                    },
                    ..Default::default()
                }
            }
        }
    }

    fn failed_page(&self, error: &str) -> Page {
        let main = match (self.kind, &self.previous) {
            (Kind::Uninstall, _) => tr!("Deinstallation fehlgeschlagen", "Uninstall failed"),
            (Kind::Install, Some(_)) => tr!("Aktualisierung fehlgeschlagen", "Update failed"),
            (Kind::Install, None) => tr!("Installation fehlgeschlagen", "Setup failed"),
        };
        Page {
            main: main.into(),
            content: error.into(),
            icon: Icon::Error,
            close: true,
            footer: log_line(),
            ..Default::default()
        }
    }

    fn config(&self) -> Config {
        Config::load_from(&self.env.config_source).config
    }

    /// The config the install wrote (in a dry run below the target).
    fn config_after(&self) -> Config {
        Config::load_from(&self.env.layout.config_file()).config
    }

    // -- Transitions --------------------------------------------------------

    fn go(&mut self, stage: Stage, page: Page) -> Reply {
        self.stage = stage;
        Reply::Navigate(Box::new(page))
    }

    /// After the choices: wait for the app to be closed, then work.
    fn proceed(&mut self) -> Reply {
        if install::client_open(&self.env.layout) {
            let page = self.close_app_page();
            return self.go(Stage::CloseApp, page);
        }
        let page = self.working_page();
        self.go(Stage::Working, page)
    }

    fn start_worker(&mut self, owner: HWND) {
        if self.worker.is_some() {
            return;
        }
        let env = self.env.clone();
        let progress = self.progress.clone();
        // HWND is not Send; the owner only parents the UAC prompt.
        let owner = owner.0 as isize;
        let worker = match (self.kind, &self.payload) {
            (Kind::Install, Some(payload)) => {
                let payload = payload.clone();
                let req = Request {
                    copilot_key: self.copilot == Some(true),
                    autostart: self.autostart,
                    models: self.models,
                };
                std::thread::spawn(move || {
                    system::com_init_mta();
                    let owner = HWND(owner as *mut _);
                    install::run(&env, &payload, &req, &progress, Some(owner)).map(Done::Installed)
                })
            }
            _ => {
                let delete = self.delete_data;
                std::thread::spawn(move || {
                    system::com_init_mta();
                    uninstall::run(&env, delete, &progress).map(|()| Done::Removed)
                })
            }
        };
        self.worker = Some(worker);
    }

    fn poll_worker(&mut self, d: &Dialog) -> Reply {
        let s = self.progress.snapshot();
        let marquee = s.total == 0;
        let pos = s.permille();
        if self.shown.0 != s.text {
            d.set_content(&s.text);
        }
        if self.shown.1 != marquee {
            d.set_marquee(marquee);
        }
        if !marquee && self.shown.2 != pos {
            d.set_progress(pos);
        }
        if self.shown.3 != s.cancellable {
            d.enable_button(ID_CANCEL, s.cancellable);
        }
        self.shown = (s.text, marquee, pos, s.cancellable);

        if !self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            return Reply::Default;
        }
        let result = match self.worker.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            _ => Err(tr!("Interner Fehler im Setup.", "Internal setup error.").into()),
        };
        match result {
            Ok(done) => {
                let page = self.finished_page(done);
                self.go(Stage::Finished, page)
            }
            Err(e) => {
                emberwick_core::error!("{e}");
                let page = self.failed_page(&e);
                self.go(Stage::Finished, page)
            }
        }
    }
}

impl Flow for Wizard {
    fn first(&mut self) -> Page {
        self.start_page()
    }

    fn on(&mut self, d: &Dialog, event: Event) -> Reply {
        match (self.stage, event) {
            (_, Event::Button(ID_CANCEL)) if self.stage == Stage::Working => {
                if self.progress.snapshot().cancellable {
                    info!("Abbruch angefordert");
                    self.progress
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    d.set_main(tr!("Wird abgebrochen …", "Cancelling…"));
                }
                Reply::Stay
            }
            (_, Event::Link(href)) => {
                // Only the pages' own web links; nothing else is ever turned into one.
                if href.starts_with("https://") && !system::open(&href) {
                    warn!("Link {href} lässt sich nicht öffnen");
                }
                Reply::Stay
            }
            (Stage::Start, Event::Verification(on)) => {
                match self.kind {
                    Kind::Install => self.autostart = on,
                    Kind::Uninstall => self.delete_data = on,
                }
                Reply::Default
            }
            (Stage::Start, Event::Button(B_INSTALL)) => {
                if self.copilot.is_some() {
                    return self.proceed();
                }
                if let Err(e) = copilot::start() {
                    warn!("Tastatur-Hook: {e}");
                }
                let page = self.detect_page();
                self.go(Stage::Detect, page)
            }
            (Stage::Start, Event::Button(B_REMOVE)) => self.proceed(),
            (Stage::Detect, Event::Timer) if copilot::detected() => {
                copilot::stop();
                info!("Copilot-Taste erkannt");
                let page = self.found_page();
                self.go(Stage::Found, page)
            }
            (Stage::Detect, Event::Button(B_NO_KEY)) => {
                copilot::stop();
                info!("Keine Copilot-Taste");
                self.copilot = Some(false);
                self.proceed()
            }
            (Stage::Found, Event::Button(id @ (B_USE_KEY | B_HOTKEY))) => {
                self.copilot = Some(id == B_USE_KEY);
                self.proceed()
            }
            (Stage::CloseApp, Event::Timer) if !install::client_open(&self.env.layout) => {
                let page = self.working_page();
                self.go(Stage::Working, page)
            }
            (Stage::Working, Event::Shown) => {
                self.shown = (String::new(), true, 0, true);
                self.start_worker(d.hwnd());
                Reply::Default
            }
            (Stage::Working, Event::Timer) => self.poll_worker(d),
            (Stage::Working, Event::Button(_)) => Reply::Stay,
            (Stage::Finished, Event::Button(B_SETTINGS)) => {
                let _ = self.env.change(
                    &format!("Einstellungen öffnen: {}", system::COPILOT_SETTINGS_URI),
                    || Ok(system::open(system::COPILOT_SETTINGS_URI)),
                );
                Reply::Stay
            }
            (Stage::Finished, Event::Button(B_OPEN_APP)) => {
                self.open_app = true;
                Reply::Default
            }
            (_, Event::Button(dialog::ID_CANCEL | dialog::ID_CLOSE)) => Reply::Default,
            // A button of a page that is already gone must not end the setup.
            (_, Event::Button(id)) => {
                warn!("Knopf {id} passt nicht zur Seite");
                Reply::Stay
            }
            _ => Reply::Default,
        }
    }
}

/// The extra terms of a model choice (Gemma's), if any.
pub fn terms(choice: Models) -> Option<&'static emberwick_models::Terms> {
    choice
        .packages()
        .iter()
        .filter_map(|id| Package::by_id(id))
        .find_map(|p| p.terms.as_ref())
}

/// The note with its link, for a page with `links`.
fn terms_link(t: &emberwick_models::Terms) -> String {
    tr!(
        "Einbettungen: {note} <a href=\"{url}\">Bedingungen lesen</a>",
        "Embeddings: {note} <a href=\"{url}\">Read the terms</a>",
        note = t.note,
        url = t.url
    )
}

/// The log file, as a footer line.
fn log_line() -> Option<String> {
    emberwick_core::log::current_path()
        .map(|p| tr!("Protokoll: {path}", "Log: {path}", path = p.display()))
}

/// What a key does, as the end of a sentence.
fn effect(app: App, hold: bool) -> &'static str {
    match app {
        App::Circle => tr!("startet die Bildschirmsuche", "starts screen search"),
        // Holding starts push-to-talk (see assist/mod.rs).
        App::Assistant if hold => tr!(
            "öffnet den Assistenten, der zuhört, solange du hältst",
            "opens the assistant, which listens until you let go"
        ),
        App::Assistant => tr!("öffnet den Assistenten", "opens the assistant"),
        App::Launcher => tr!("öffnet die Schnellsuche", "opens the quick search"),
    }
}

/// What `key` does with these settings: an app alone on it gets tap and hold.
fn key_effect(c: &Config, key: Key) -> String {
    let targets = shortcut::keymap(c)
        .into_iter()
        .find(|(k, _)| *k == key)
        .map(|(_, t)| t)
        .unwrap_or_default();
    if let Some(app) = targets.single() {
        return match app {
            App::Assistant => tr!(
                "öffnet den Assistenten, gehalten hört er zu, solange du hältst",
                "opens the assistant; held, it listens until you let go"
            )
            .into(),
            other => effect(other, false).into(),
        };
    }
    let parts: Vec<String> = [
        targets
            .tap
            .map(|a| tr!("kurz drücken {e}", "a short press {e}", e = effect(a, false))),
        targets
            .hold
            .map(|a| tr!("gedrückt halten {e}", "pressing and holding {e}", e = effect(a, true))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        tr!("derzeit ohne Aktion", "currently does nothing").into()
    } else {
        parts.join(", ")
    }
}

/// What the Copilot key will do once the setup gave it to the apps.
fn like_copilot(c: &Config) -> String {
    let mut c = c.clone();
    crate::install::apply_trigger(&mut c, true, || None);
    key_effect(&c, Key::Copilot)
}

fn hotkey_effect(c: &Config, chord: &str) -> String {
    match emberwick_core::hotkey::Chord::parse(chord) {
        Ok(chord) => key_effect(c, Key::Chord(chord)),
        Err(_) => tr!("derzeit ohne Aktion", "currently does nothing").into(),
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect::<String>() + ".",
        None => String::new(),
    }
}

/// Shows the wizard; returns whether it ended with the app to be opened.
pub fn run(mut wizard: Wizard, close_after: Option<u32>) -> bool {
    let title = wizard.title();
    dialog::run(&mut wizard, &title, close_after);
    wizard.finish();
    wizard.open_app
}

/// A message box in the setup's style, for errors before the wizard.
pub fn error(title: &str, text: &str, close_after: Option<u32>) {
    struct Once(Page);
    impl Flow for Once {
        fn first(&mut self) -> Page {
            std::mem::take(&mut self.0)
        }
        fn on(&mut self, _: &Dialog, _: Event) -> Reply {
            Reply::Default
        }
    }
    let page = Page {
        main: title.into(),
        content: text.into(),
        icon: Icon::Error,
        close: true,
        ..Default::default()
    };
    dialog::run(
        &mut Once(page),
        &tr!("{name} – Setup", "{name} Setup", name = DISPLAY_NAME),
        close_after,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_texts_follow_the_config() {
        let mut c = Config::default();
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(
            like_copilot(&c),
            "kurz drücken startet die Bildschirmsuche, gedrückt halten öffnet den Assistenten, \
             der zuhört, solange du hältst"
        );
        {
            let _en = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
            assert_eq!(
                capitalize(&like_copilot(&c)),
                "A short press starts screen search, pressing and holding opens the assistant, \
                 which listens until you let go."
            );
        }
        // Alone on the key, the screen search opens on any press.
        c.assistant.shortcuts.clear();
        c.circle.shortcuts = vec![emberwick_core::config::Shortcut::copilot(emberwick_core::config::Press::Tap)];
        assert_eq!(capitalize(&like_copilot(&c)), "Startet die Bildschirmsuche.");
        let mut chord = Config::default();
        crate::install::apply_trigger(&mut chord, false, || Some("Strg+Alt+K".into()));
        assert_eq!(
            hotkey_effect(&chord, "Strg+Alt+K"),
            "kurz drücken startet die Bildschirmsuche, gedrückt halten öffnet den Assistenten, \
             der zuhört, solange du hältst"
        );
        chord.circle.enabled = false;
        assert_eq!(
            hotkey_effect(&chord, "Strg+Alt+K"),
            "öffnet den Assistenten, gehalten hört er zu, solange du hältst"
        );
    }
}
