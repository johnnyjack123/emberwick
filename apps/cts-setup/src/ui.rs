//! The interactive setup: a few task dialog pages for install, update and uninstall.

use std::sync::Arc;
use std::thread::JoinHandle;

use windows::Win32::Foundation::HWND;

use cts_core::app::DISPLAY_NAME;
use cts_core::config::{Config, HotkeyAction, KeyAction};
use cts_core::{info, warn};
use cts_models::{Package, State};
use cts_setup::names;
use cts_setup::payload::Payload;

use crate::args::Models;
use crate::copilot;
use crate::dialog::{self, Bar, Dialog, Event, Flow, ID_CANCEL, Icon, Page, Reply};
use crate::env::Env;
use crate::install::{self, Copilot, Outcome, Request};
use crate::progress::Progress;
use crate::system;
use crate::uninstall;

const B_INSTALL: i32 = 100;
const R_OCR: i32 = 101;
const R_ALL: i32 = 102;
const R_NONE: i32 = 103;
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
        let models = models.unwrap_or_else(|| default_models(&env));
        let autostart = autostart.unwrap_or(if env.config_source.exists() {
            config.general.autostart
        } else {
            true
        });
        // Without the package there is nothing to ask: the hotkey it is. An earlier
        // choice still counts, its registered package stays (see install.rs).
        let unsigned = (!cts_setup::carries_package(&payload.index)).then_some(false);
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
            Kind::Install => format!("{DISPLAY_NAME} – Installation"),
            Kind::Uninstall => format!("{DISPLAY_NAME} – Deinstallation"),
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
            format!(
                "Probelauf: Dateien landen nur in {}, Änderungen am System werden nur protokolliert.",
                self.env.layout.logs_dir.display()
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
                format!("{DISPLAY_NAME} aktualisieren"),
                format!(
                    "Version {old} wird durch {new_version} ersetzt. Einstellungen, Verlauf und \
                     Modelle bleiben erhalten. {DISPLAY_NAME} wird dafür kurz beendet."
                ),
                "Aktualisieren",
            ),
            None => (
                format!("{DISPLAY_NAME} installieren"),
                format!(
                    "{DISPLAY_NAME} {new_version} wird nur für dich installiert, ohne \
                     Administratorrechte.\n\nText- und Spracherkennung laufen auf deinem Gerät. \
                     Die Modelle dafür werden einmalig geladen:"
                ),
                "Installieren",
            ),
        };
        let dir = &self.env.layout.models_dir;
        let size = |ids: &[&str]| {
            let (total, missing) =
                ids.iter()
                    .filter_map(|id| Package::by_id(id))
                    .fold((0, 0), |(t, m), p| {
                        let missing: u64 = p.incomplete_files(dir).iter().map(|f| f.size).sum();
                        (t + p.total_size(), m + missing)
                    });
            if missing == 0 {
                "bereits vorhanden".to_string()
            } else if missing < total {
                format!("noch {} zu laden", cts_models::human_size(missing))
            } else {
                cts_models::human_size(total)
            }
        };
        let mut footer = format!("Programmordner: {}", self.env.layout.install_dir.display());
        if self
            .payload
            .as_ref()
            .is_some_and(|p| !cts_setup::carries_package(&p.index))
        {
            let note = if self.copilot == Some(true) {
                "Die Copilot-Taste bleibt, wie sie eingerichtet ist."
            } else {
                "Statt der Copilot-Taste richtet sie ein Tastenkürzel ein."
            };
            footer = format!("Unsignierte Testversion: {note}\n{footer}");
        }
        if let Some(note) = self.dry_run_note() {
            footer = format!("{note}\n{footer}");
        }
        Page {
            main,
            content: intro,
            radios: vec![
                (
                    R_OCR,
                    format!(
                        "Texterkennung für Circle to Search ({})",
                        size(Models::Ocr.packages())
                    ),
                ),
                (
                    R_ALL,
                    format!(
                        "Texterkennung und Spracheingabe für den Assistenten ({})",
                        size(Models::All.packages())
                    ),
                ),
                (
                    R_NONE,
                    "Jetzt keine Modelle laden (geht später in der App)".into(),
                ),
            ],
            default_radio: match self.models {
                Models::Ocr => R_OCR,
                Models::All => R_ALL,
                Models::None => R_NONE,
            },
            verification: Some(("Beim Anmelden automatisch starten".into(), self.autostart)),
            buttons: vec![(B_INSTALL, button.into())],
            default_button: B_INSTALL,
            cancel: true,
            footer: Some(footer),
            ..Default::default()
        }
    }

    fn detect_page(&self) -> Page {
        Page {
            main: "Hat deine Tastatur eine Copilot-Taste?".into(),
            content: format!(
                "Dann drück sie jetzt einmal. {DISPLAY_NAME} kann sie übernehmen: {}.\n\n\
                 Sie sitzt meist rechts neben der Leertaste.",
                like_copilot(&self.config())
            ),
            buttons: vec![(B_NO_KEY, "Keine Copilot-Taste".into())],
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
        let mut content = format!("Soll die Copilot-Taste {DISPLAY_NAME} öffnen?");
        if !trusted {
            content.push_str(
                "\n\nDafür muss Windows dem Zertifikat der App einmalig vertrauen. Das braucht \
                 Administratorrechte, Windows fragt gleich danach.",
            );
        }
        Page {
            main: "Copilot-Taste erkannt".into(),
            content,
            command_links: true,
            buttons: vec![
                (
                    B_USE_KEY,
                    format!("Copilot-Taste verwenden\n{}", capitalize(&like_copilot(&self.config()))),
                ),
                (
                    B_HOTKEY,
                    "Lieber ein Tastenkürzel\nZum Beispiel Strg+Alt+Leertaste, in der App änderbar."
                        .into(),
                ),
            ],
            shield: if trusted { vec![] } else { vec![B_USE_KEY] },
            cancel: true,
            ..Default::default()
        }
    }

    fn close_app_page(&self) -> Page {
        Page {
            main: format!("Bitte schließe {DISPLAY_NAME}"),
            content: "Die App ist geöffnet und hält Dateien fest, die ersetzt werden. Sobald sie \
                      geschlossen ist, geht es von selbst weiter."
                .into(),
            icon: Icon::Warning,
            cancel: true,
            bar: Bar::Marquee,
            ..Default::default()
        }
    }

    fn working_page(&self) -> Page {
        let main = match (self.kind, &self.previous) {
            (Kind::Uninstall, _) => format!("{DISPLAY_NAME} wird deinstalliert …"),
            (Kind::Install, Some(_)) => format!("{DISPLAY_NAME} wird aktualisiert …"),
            (Kind::Install, None) => format!("{DISPLAY_NAME} wird installiert …"),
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
            main: format!("{DISPLAY_NAME} deinstallieren?"),
            content: "Entfernt werden das Programm, der Startmenü-Eintrag, der Autostart und die \
                      Registrierung für die Copilot-Taste."
                .into(),
            verification: Some((
                "Auch Verlauf, Einstellungen, Modelle und den API-Schlüssel löschen".into(),
                self.delete_data,
            )),
            buttons: vec![(B_REMOVE, "Deinstallieren".into())],
            default_button: ID_CANCEL,
            cancel: true,
            footer: self.dry_run_note(),
            ..Default::default()
        }
    }

    fn finished_page(&self, done: Done) -> Page {
        let log = cts_core::log::current_path().map(|p| format!("Protokoll: {}", p.display()));
        match done {
            Done::Removed => {
                let mut content = format!("{DISPLAY_NAME} wurde entfernt.");
                if !self.delete_data {
                    content.push_str(&format!(
                        "\n\nVerlauf, Einstellungen und Modelle liegen weiter in {} und {}.",
                        self.env.layout.data_dir.display(),
                        self.env.layout.config_dir.display()
                    ));
                }
                Page {
                    main: "Deinstallation abgeschlossen".into(),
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
                    Copilot::Ready => lines.push(format!(
                        "Die Copilot-Taste gehört jetzt {DISPLAY_NAME}: {}.",
                        like_copilot(&config)
                    )),
                    Copilot::ChooseInSettings => lines.push(format!(
                        "Ein Schritt fehlt noch: Wähle in den Einstellungen unter „Copilot-Taste \
                         auf der Tastatur anpassen“ die App {DISPLAY_NAME} aus."
                    )),
                    Copilot::TrustDeclined => lines.push(
                        "Ohne Administratorrechte kann die App die Copilot-Taste nicht übernehmen."
                            .into(),
                    ),
                    Copilot::Failed(e) => {
                        lines.push(format!("Die Copilot-Taste ließ sich nicht einrichten: {e}"))
                    }
                    Copilot::NotUsed => {}
                }
                if let Some(chord) = &out.hotkey {
                    lines.push(format!(
                        "Dein Tastenkürzel ist {chord}: {}. Ändern kannst du es in der App unter \
                         Tastenkürzel.",
                        hotkey_effect(&config)
                    ));
                }
                if self.models == Models::None {
                    lines.push(
                        "Die Modelle kannst du später in der App laden (Seite „Modelle“).".into(),
                    );
                }
                for note in &out.model_notes {
                    lines.push(format!("Modell fehlt noch – {note}"));
                }
                let choose = out.copilot == Copilot::ChooseInSettings;
                let mut buttons = Vec::new();
                if choose {
                    buttons.push((B_SETTINGS, "Einstellungen öffnen".to_string()));
                }
                buttons.push((B_OPEN_APP, "App öffnen".to_string()));
                Page {
                    main: if out.updated {
                        format!("{DISPLAY_NAME} ist aktualisiert")
                    } else {
                        format!("{DISPLAY_NAME} ist installiert")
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
            (Kind::Uninstall, _) => "Deinstallation fehlgeschlagen",
            (Kind::Install, Some(_)) => "Aktualisierung fehlgeschlagen",
            (Kind::Install, None) => "Installation fehlgeschlagen",
        };
        Page {
            main: main.into(),
            content: error.into(),
            icon: Icon::Error,
            close: true,
            footer: cts_core::log::current_path().map(|p| format!("Protokoll: {}", p.display())),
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
            _ => Err("Interner Fehler im Setup.".into()),
        };
        match result {
            Ok(done) => {
                let page = self.finished_page(done);
                self.go(Stage::Finished, page)
            }
            Err(e) => {
                cts_core::error!("{e}");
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
                    d.set_main("Wird abgebrochen …");
                }
                Reply::Stay
            }
            (Stage::Start, Event::Radio(id)) => {
                self.models = match id {
                    R_ALL => Models::All,
                    R_NONE => Models::None,
                    _ => Models::Ocr,
                };
                Reply::Default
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

/// OCR by default; everything if speech is already there (an update).
fn default_models(env: &Env) -> Models {
    let complete = |id| {
        Package::by_id(id).is_some_and(|p| p.scan(&env.layout.models_dir).state == State::Complete)
    };
    if complete("parakeet") {
        Models::All
    } else {
        Models::Ocr
    }
}

/// What a key does, as the end of a German sentence.
fn effect(action: KeyAction, hold: bool) -> Option<&'static str> {
    match action {
        KeyAction::None => None,
        KeyAction::Circle => Some("startet Circle to Search"),
        // Holding starts push-to-talk (see assist/mod.rs).
        KeyAction::Assistant if hold => {
            Some("öffnet den Assistenten, der zuhört, solange du hältst")
        }
        KeyAction::Assistant => Some("öffnet den Assistenten"),
    }
}

fn like_copilot(c: &Config) -> String {
    let parts: Vec<String> = [
        effect(c.hotkeys.tap_action, false).map(|e| format!("kurz drücken {e}")),
        effect(c.hotkeys.hold_action, true).map(|e| format!("gedrückt halten {e}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "derzeit ohne Aktion".into()
    } else {
        parts.join(", ")
    }
}

fn hotkey_effect(c: &Config) -> String {
    match c.hotkeys.extra_hotkey_action {
        HotkeyAction::LikeCopilot => like_copilot(c),
        HotkeyAction::Assistant => effect(KeyAction::Assistant, false)
            .unwrap_or_default()
            .into(),
        HotkeyAction::Circle => effect(KeyAction::Circle, false).unwrap_or_default().into(),
        HotkeyAction::None => "derzeit ohne Aktion".into(),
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
        &format!("{DISPLAY_NAME} – Setup"),
        close_after,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_texts_follow_the_config() {
        let mut c = Config::default();
        assert_eq!(
            like_copilot(&c),
            "kurz drücken startet Circle to Search, gedrückt halten öffnet den Assistenten, \
             der zuhört, solange du hältst"
        );
        c.hotkeys.hold_action = KeyAction::None;
        assert_eq!(
            capitalize(&like_copilot(&c)),
            "Kurz drücken startet Circle to Search."
        );
        c.hotkeys.extra_hotkey_action = HotkeyAction::Assistant;
        assert_eq!(hotkey_effect(&c), "öffnet den Assistenten");
    }
}
