//! Suche page: the launcher's settings (rows of the settings form, see
//! `settings::on_search_page`) and the folders its notes search may read.
//!
//! Every runtime call runs on a thread of its own with a fresh connection: adding a
//! folder waits up to two minutes for the user's consent, and the list must keep
//! updating meanwhile.

pub mod logic;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use emberwick_core::app;
use emberwick_core::config::Config;
use emberwick_core::ipc::{self, Command, HotkeyState};
use emberwick_core::tr;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, VecModel};

use crate::ui::{self, Severity};
use crate::{AppWindow, FolderRow, SearchState};
use logic::{Failure, Folder, Op, Runtime};

/// Page index in `ui/app.slint`.
pub const PAGE: i32 = 4;

const POLL: Duration = Duration::from_secs(1);

struct Ctl {
    folders: Vec<Folder>,
    rows: Rc<VecModel<FolderRow>>,
    visible: bool,
    listing: bool,
    poll: Timer,
    /// `--search-demo`: synthetic folders, no runtime.
    demo: bool,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

pub fn init(ui: &AppWindow, demo: bool) {
    let rows = Rc::new(VecModel::<FolderRow>::default());
    let state = ui.global::<SearchState>();
    state.set_folders(ModelRc::from(rows.clone()));
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            folders: Vec::new(),
            rows,
            visible: false,
            listing: false,
            poll: Timer::default(),
            demo,
        })
    });

    let w = ui.as_weak();
    state.on_add_folder(move || add_folder(&w.unwrap()));
    let w = ui.as_weak();
    state.on_remove_folder(move |index| ask_remove(&w.unwrap(), &index));
    let w = ui.as_weak();
    state.on_sync_folder(move |index| sync(&w.unwrap(), Some(index.to_string())));
    let w = ui.as_weak();
    state.on_sync_all(move || sync(&w.unwrap(), None));
    let w = ui.as_weak();
    state.on_open_folder(move |path| {
        let path = PathBuf::from(path.as_str());
        if !crate::win::open_in_explorer(&path) {
            ui::toast(
                &w.unwrap(),
                tr!(
                    "Der Ordner lässt sich nicht öffnen.",
                    "Can't open the folder."
                ),
                Severity::Warning,
            );
        }
    });
    let w = ui.as_weak();
    state.on_open_models(move || {
        let ui = w.unwrap();
        ui.global::<crate::AppState>().set_page(2);
        crate::page_changed(&ui, 2);
    });
    let w = ui.as_weak();
    state.on_reload(move || load(&w.unwrap()));
}

/// The page became visible: list the folders, check the model and the hotkey.
pub fn page_shown(ui: &AppWindow) {
    with(|c| c.visible = true);
    show_model(ui);
    refresh_hotkey(ui, Duration::ZERO);
    load(ui);
}

/// Another page is showing: no more polling.
pub fn page_hidden() {
    with(|c| {
        c.visible = false;
        c.poll.stop();
    });
}

/// Texts in the current language after it changed.
pub fn relabel(ui: &AppWindow) {
    show_rows();
    show_model(ui);
    refresh_hotkey(ui, Duration::ZERO);
}

/// After the settings were saved: the background process registers the hotkey anew.
pub fn config_saved(ui: &AppWindow) {
    show_model(ui);
    // The daemon applies the settings after it has answered `ConfigChanged`.
    refresh_hotkey(ui, Duration::from_millis(600));
}

/// Opens a connection: the runtime, started if needed, or the demo.
fn connect(demo: bool) -> Result<Box<dyn Runtime>, Failure> {
    if demo {
        return Ok(Box::new(logic::demo::Demo));
    }
    let mut client = emberwick_runtime_client::Client::connect()?;
    client.hello(app::RUNTIME_CLIENT_NAME)?;
    Ok(Box::new(client))
}

/// Runs `job` against the runtime on a thread and hands its result to `done` on the
/// UI thread.
fn run<T: Send + 'static>(
    ui: &AppWindow,
    job: impl FnOnce(&mut dyn Runtime) -> Result<T, Failure> + Send + 'static,
    done: impl FnOnce(&AppWindow, Result<T, Failure>) + Send + 'static,
) {
    let demo = with(|c| c.demo).unwrap_or(false);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = connect(demo).and_then(|mut rt| job(rt.as_mut()));
        let _ = weak.upgrade_in_event_loop(move |ui| done(&ui, result));
    });
}

fn load(ui: &AppWindow) {
    let already = with(|c| std::mem::replace(&mut c.listing, true)).unwrap_or(true);
    if already {
        return;
    }
    let state = ui.global::<SearchState>();
    if with(|c| c.folders.is_empty()).unwrap_or(true) {
        state.set_loading(true);
    }
    run(ui, logic::list, |ui, result| {
        let state = ui.global::<SearchState>();
        state.set_loading(false);
        let poll = with(|c| {
            c.listing = false;
            match result {
                Ok(folders) => {
                    c.folders = folders;
                    state.set_status(SharedString::new());
                }
                Err(e) => {
                    emberwick_core::warn!("Ordnerliste der Notizsuche: {e:?}");
                    state.set_status(logic::message(&e, Op::List).into());
                    state.set_status_kind(3);
                }
            }
            c.visible && logic::needs_poll(&c.folders)
        })
        .unwrap_or(false);
        show_rows();
        if poll {
            let w = ui.as_weak();
            with(|c| {
                c.poll
                    .start(slint::TimerMode::SingleShot, POLL, move || {
                        if let Some(ui) = w.upgrade()
                            && with(|c| c.visible).unwrap_or(false)
                        {
                            load(&ui);
                        }
                    })
            });
        }
    });
}

fn show_rows() {
    with(|c| {
        let rows: Vec<FolderRow> = c
            .folders
            .iter()
            .map(|f| {
                let (status, tone) = f.status();
                FolderRow {
                    index: f.index.as_str().into(),
                    name: f.name().into(),
                    path: f.path.as_str().into(),
                    status: status.into(),
                    detail: f.detail().into(),
                    tone: tone.as_int(),
                    busy: f.busy(),
                    progress: f.progress(),
                }
            })
            .collect();
        c.rows.set_vec(rows);
    });
}

fn show_model(ui: &AppWindow) {
    let config = Config::load().config;
    let m = logic::model_state(&config, &emberwick_core::paths::models_dir());
    let state = ui.global::<SearchState>();
    state.set_model_name(m.name.into());
    state.set_model_status(m.text.into());
    state.set_model_state(m.state);
}

/// Asks the background process how it registered the launcher hotkey.
fn refresh_hotkey(ui: &AppWindow, after: Duration) {
    let demo = with(|c| c.demo).unwrap_or(false);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        std::thread::sleep(after);
        let answer = if demo {
            Some(HotkeyState::Taken)
        } else {
            ipc::find_daemon()
                .and_then(|hwnd| ipc::query(hwnd, None, Command::QueryLauncherHotkey).ok())
                .and_then(HotkeyState::from_result)
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // The saved settings: the daemon registers those, not unsaved edits.
            let launcher = Config::load().config.launcher;
            let text = logic::hotkey_warning(&launcher.hotkey, launcher.enabled, answer);
            ui.global::<SearchState>().set_hotkey_warning(text.into());
        });
    });
}

fn add_folder(ui: &AppWindow) {
    if ui.global::<SearchState>().get_adding() {
        return;
    }
    let owner = crate::win::hwnd(ui.window());
    let Some(folder) = crate::win::pick_folder_dialog(owner) else {
        return;
    };
    let state = ui.global::<SearchState>();
    state.set_adding(true);
    state.set_status(SharedString::new());
    emberwick_core::info!("Ordner für die Notizsuche angefragt: {}", folder.display());
    run(
        ui,
        move |rt| logic::add(rt, &folder),
        |ui, result| {
            let state = ui.global::<SearchState>();
            state.set_adding(false);
            match result {
                Ok(text) => ui::toast(ui, &text, Severity::Success),
                Err(e) => {
                    emberwick_core::warn!("Ordner nicht hinzugefügt: {e:?}");
                    state.set_status(logic::message(&e, Op::Add).into());
                    state.set_status_kind(2);
                }
            }
            load(ui);
        },
    );
}

fn ask_remove(ui: &AppWindow, index: &str) {
    let name = with(|c| {
        c.folders
            .iter()
            .find(|f| f.index == index)
            .map(|f| f.name())
    })
    .flatten()
    .unwrap_or_default();
    ui::confirm(
        ui,
        &tr!(
            "„{name}“ aus der Notizsuche entfernen?",
            "Remove \"{name}\" from the notes search?",
            name = name
        ),
        tr!(
            "Der Launcher findet die Notizen darin dann nicht mehr. Die Notizen selbst bleiben unverändert; nutzt kein anderes Programm den Ordner, wird nur sein Suchindex gelöscht.",
            "The launcher won't find its notes any more. The notes themselves stay as they are; if no other program uses the folder, only its search index is deleted."
        ),
        tr!("Entfernen", "Remove"),
        &format!("{REMOVE_ACTION}{index}"),
    );
}

/// Dialog action prefix of [`ask_remove`], handled by [`remove_confirmed`].
pub const REMOVE_ACTION: &str = "remove-folder:";

pub fn remove_confirmed(ui: &AppWindow, index: &str) {
    let index = index.to_string();
    run(
        ui,
        move |rt| logic::remove(rt, &index),
        |ui, result| {
            match result {
                Ok(()) => ui::toast(
                    ui,
                    tr!("Ordner entfernt.", "Folder removed."),
                    Severity::Success,
                ),
                Err(e) => ui::toast(ui, &logic::message(&e, Op::Remove), Severity::Warning),
            }
            load(ui);
        },
    );
}

fn sync(ui: &AppWindow, index: Option<String>) {
    run(
        ui,
        move |rt| logic::sync(rt, index.as_deref()),
        |ui, result| {
            match result {
                Ok(_) => ui::toast(
                    ui,
                    tr!("Abgleich gestartet.", "Sync started."),
                    Severity::Info,
                ),
                Err(e) => ui::toast(ui, &logic::message(&e, Op::Sync), Severity::Warning),
            }
            load(ui);
        },
    );
}
