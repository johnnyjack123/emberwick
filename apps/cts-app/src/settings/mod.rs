//! Settings page: binds the [`form::Form`] to the UI, saves through cts-core and
//! tells the running background process.

pub mod form;
pub mod overrides;
pub mod schema;

use std::cell::RefCell;
use std::rc::Rc;

use cts_core::config::{Config, Theme};
use cts_core::ipc::{self, Command, IpcError};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::catalog::Catalog;
use crate::ui::{self, Severity};
use crate::{AppWindow, ModelRow, SettingRow, SettingsState};
use form::{Form, ModelInfo};
use overrides::Control;
use schema::Item;

struct Ctl {
    form: Form,
    catalog: Catalog,
    catalog_busy: bool,
    rows: Rc<VecModel<SettingRow>>,
    /// Theme of the saved config, to undo a live preview.
    saved_theme: Theme,
    /// Query and kind of the model picker's list.
    picker: (String, bool),
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

pub fn init(ui: &AppWindow, loaded: &cts_core::config::Loaded) {
    let form = Form::new(&loaded.config);
    let rows = Rc::new(VecModel::<SettingRow>::default());
    let state = ui.global::<SettingsState>();
    state.set_rows(ModelRc::from(rows.clone()));
    if !loaded.problems.is_empty() {
        let list: Vec<String> = loaded.problems.iter().map(|p| p.to_string()).collect();
        state.set_problems(
            format!(
                "Sie wurden durch Standardwerte ersetzt und beim nächsten Speichern korrigiert: {}",
                list.join("; ")
            )
            .into(),
        );
    }
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            form,
            catalog: Catalog::default(),
            catalog_busy: false,
            rows,
            saved_theme: loaded.config.ui.theme,
            picker: (String::new(), false),
        })
    });
    rebuild(ui);

    let w = ui.as_weak();
    state.on_toggled(move |key, on| {
        with(|c| c.form.set_bool(&key, on));
        refresh(&w.unwrap());
    });
    let w = ui.as_weak();
    state.on_edited(move |key, text| {
        with(|c| c.form.set_text(&key, &text));
        refresh(&w.unwrap());
    });
    let w = ui.as_weak();
    state.on_chosen(move |key, index| {
        with(|c| c.form.set_choice(&key, index.max(0) as usize));
        let ui = w.unwrap();
        if key == "ui.theme" {
            preview_theme(&ui);
        }
        if key == "assistant.service" {
            // Shows the chosen service's settings instead of the previous one's.
            rebuild(&ui);
        } else {
            refresh(&ui);
        }
    });
    state.on_chord_from_key(|text, ctrl, alt, shift, meta| {
        form::chord_from_key(&text, ctrl, alt, shift, meta).into()
    });
    let w = ui.as_weak();
    state.on_save(move || save(&w.unwrap()));
    let w = ui.as_weak();
    state.on_discard(move || {
        with(|c| c.form.discard());
        let ui = w.unwrap();
        ui.global::<SettingsState>().set_save_error(SharedString::new());
        preview_theme(&ui);
        rebuild(&ui);
    });
    let w = ui.as_weak();
    state.on_reset_defaults(move || {
        ui::confirm(
            &w.unwrap(),
            "Alle Einstellungen zurücksetzen?",
            "Alle Werte werden auf die Standardeinstellungen gesetzt. Gespeichert wird erst mit „Speichern“. Die API-Schlüssel bleiben erhalten.",
            "Zurücksetzen",
            "reset-settings",
        );
    });
    let w = ui.as_weak();
    state.on_filter_models(move |query, vision| filter_models(&w.unwrap(), &query, vision));
    let w = ui.as_weak();
    state.on_refresh_models(move || load_catalog(&w.unwrap(), true));

    crate::apikey::init(ui);
}

/// Called after the user confirmed the reset dialog.
pub fn reset_to_defaults(ui: &AppWindow) {
    with(|c| c.form.reset_to_defaults());
    preview_theme(ui);
    rebuild(ui);
}

/// The page became visible: fetch the model list once, for the notes under the
/// model fields.
pub fn page_shown(ui: &AppWindow) {
    let needed = with(|c| !c.catalog.is_loaded() && !c.catalog_busy).unwrap_or(false);
    if needed {
        load_catalog(ui, false);
    }
}

/// The current (possibly unsaved) text of a setting.
pub fn text_value(path: &str) -> String {
    with(|c| c.form.str_value(path).to_string()).unwrap_or_default()
}

/// Updates the API key cards after a key was stored, removed or checked.
pub fn refresh_keys() {
    with(|c| {
        for i in 0..c.rows.row_count() {
            let Some(mut row) = c.rows.row_data(i) else {
                continue;
            };
            if row.kind != 9 {
                continue;
            }
            let Some(service) = cts_core::config::AiService::ALL
                .iter()
                .copied()
                .find(|s| s.as_str() == row.key.as_str())
            else {
                continue;
            };
            let before = row.clone();
            crate::apikey::fill_row(&mut row, service);
            if row != before {
                c.rows.set_row_data(i, row);
            }
        }
    });
}

/// Unsaved changes, to warn before closing.
pub fn is_dirty() -> bool {
    with(|c| c.form.is_dirty()).unwrap_or(false)
}

fn row_for(item: &Item, form: &Form, models: &dyn ModelInfo) -> SettingRow {
    let mut row = SettingRow::default();
    match item {
        Item::Section { key, title, help } => {
            row.kind = 0;
            row.key = key.into();
            row.label = title.into();
            row.help = help.into();
        }
        Item::SubSection { title, .. } => {
            row.kind = 8;
            row.label = title.into();
        }
        Item::ApiKey(service) => crate::apikey::fill_row(&mut row, *service),
        Item::Field(field) => {
            row.key = field.path.as_str().into();
            row.label = field.label.as_str().into();
            row.help = field.help.as_str().into();
            row.glyph = field.glyph.into();
            match &field.control {
                Control::Switch => row.kind = 1,
                Control::Choice(name) => {
                    row.kind = 2;
                    let labels: Vec<SharedString> = schema::find_choice(name)
                        .map(|c| c.options.iter().map(|(_, l)| SharedString::from(*l)).collect())
                        .unwrap_or_default();
                    row.choices = ModelRc::new(VecModel::from(labels));
                }
                Control::Text {
                    placeholder,
                    multiline,
                } => {
                    row.kind = if *multiline { 4 } else { 3 };
                    row.placeholder = (*placeholder).into();
                }
                Control::Number { unit, .. } => {
                    row.kind = 5;
                    row.unit = (*unit).into();
                }
                Control::Hotkey => row.kind = 6,
                Control::Model { vision } => {
                    row.kind = 7;
                    row.unit = if *vision { "vision".into() } else { SharedString::new() };
                    row.placeholder = if *vision {
                        "leer = Sprachmodell".into()
                    } else {
                        "anbieter/modell".into()
                    };
                }
                Control::Language => {
                    row.kind = 3;
                    row.placeholder = "leer = automatisch".into();
                }
                Control::Price => {
                    row.kind = 10;
                    row.unit = "$ / Mio.".into();
                    row.placeholder = "unbekannt".into();
                }
            }
            apply(&mut row, &form.row(&field.path, models));
        }
    }
    row
}

fn apply(row: &mut SettingRow, state: &form::RowState) {
    row.checked = state.checked;
    row.text = state.text.as_str().into();
    row.choice = state.choice;
    row.error = state.error.as_str().into();
    row.note = state.note.as_str().into();
    row.note_kind = state.note_kind;
}

/// Replaces all rows; used when values change other than by typing, since a
/// LineEdit no longer follows its binding once the user typed into it.
fn rebuild(ui: &AppWindow) {
    with(|c| {
        let rows: Vec<SettingRow> = c
            .form
            .items
            .iter()
            .filter(|item| c.form.is_shown(item))
            .map(|item| row_for(item, &c.form, &c.catalog))
            .collect();
        c.rows.set_vec(rows);
    });
    update_flags(ui);
}

/// Updates errors and notes in place, touching only rows that changed.
fn refresh(ui: &AppWindow) {
    with(|c| {
        for i in 0..c.rows.row_count() {
            let Some(mut row) = c.rows.row_data(i) else {
                continue;
            };
            if !matches!(row.kind, 1..=7 | 10) {
                continue;
            }
            let state = c.form.row(&row.key, &c.catalog);
            let before = row.clone();
            // A field the user typed into no longer follows its binding, so this
            // only matters when the page is built again from the rows.
            apply(&mut row, &state);
            if row != before {
                c.rows.set_row_data(i, row);
            }
        }
    });
    update_flags(ui);
}

fn update_flags(ui: &AppWindow) {
    let (dirty, errors) = with(|c| (c.form.is_dirty(), c.form.has_errors(&c.catalog))).unwrap_or((false, false));
    let state = ui.global::<SettingsState>();
    state.set_dirty(dirty);
    state.set_has_errors(errors);
}

fn preview_theme(ui: &AppWindow) {
    let theme = with(|c| {
        c.form
            .config()
            .map(|cfg| cfg.ui.theme)
            .unwrap_or(c.saved_theme)
    });
    if let Some(theme) = theme {
        crate::apply_theme(ui, theme);
    }
}

fn save(ui: &AppWindow) {
    let state = ui.global::<SettingsState>();
    let result = with(|c| -> Result<bool, String> {
        if c.form.has_errors(&c.catalog) {
            return Err("Bitte zuerst die markierten Eingaben korrigieren.".into());
        }
        let config = c.form.config()?;
        save_config(&config)?;
        c.form.mark_saved();
        c.saved_theme = config.ui.theme;
        Ok(config.assistant.extended_metadata)
    });
    match result {
        Some(Ok(extended)) => {
            state.set_save_error(SharedString::new());
            state.set_problems(SharedString::new());
            update_flags(ui);
            notify_daemon(ui);
            crate::history::set_extended(ui, extended);
        }
        Some(Err(e)) => state.set_save_error(e.into()),
        None => {}
    }
}

fn save_config(config: &Config) -> Result<(), String> {
    let path = cts_core::paths::config_file();
    config.save_to(&path).map_err(|e| {
        cts_core::error!("Einstellungen nicht gespeichert: {e}");
        format!("Speichern fehlgeschlagen: {e}")
    })?;
    cts_core::info!("Einstellungen gespeichert");
    Ok(())
}

/// The background process reloads its settings on `ConfigChanged`. Sent from a
/// thread because a busy receiver may take up to the IPC timeout.
fn notify_daemon(ui: &AppWindow) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = ipc::send_to_daemon(Command::ConfigChanged);
        let _ = weak.upgrade_in_event_loop(move |ui| match result {
            Ok(()) => ui::toast(&ui, "Gespeichert.", Severity::Success),
            Err(IpcError::NotRunning) => ui::toast(
                &ui,
                "Gespeichert. Der Hintergrunddienst läuft nicht; die Änderungen gelten beim nächsten Start.",
                Severity::Info,
            ),
            Err(e) => {
                cts_core::warn!("ConfigChanged nicht zugestellt: {e}");
                ui::toast(
                    &ui,
                    &format!("Gespeichert, aber der Hintergrunddienst hat nicht reagiert ({e}). Die Änderungen gelten nach einem Neustart."),
                    Severity::Warning,
                )
            }
        });
    });
}

fn filter_models(ui: &AppWindow, query: &str, vision: bool) {
    with(|c| c.picker = (query.to_string(), vision));
    show_models(ui);
    page_shown(ui);
}

fn show_models(ui: &AppWindow) {
    let entries = with(|c| c.catalog.filter(&c.picker.0, c.picker.1)).unwrap_or_default();
    let rows: Vec<ModelRow> = entries
        .into_iter()
        .map(|e| ModelRow {
            id: e.id.into(),
            name: e.name.into(),
            image: e.image,
            price: e.price.into(),
        })
        .collect();
    ui.global::<SettingsState>()
        .set_models(ModelRc::new(VecModel::from(rows)));
}

fn load_catalog(ui: &AppWindow, force: bool) {
    let already = with(|c| std::mem::replace(&mut c.catalog_busy, true)).unwrap_or(true);
    if already {
        return;
    }
    let state = ui.global::<SettingsState>();
    state.set_catalog_busy(true);
    if force {
        state.set_catalog_status("Wird aktualisiert …".into());
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        // A cached list shows up at once even if the refresh needs the network.
        if !force && let Some(cached) = cts_net::ModelCatalog::cached(&crate::catalog::cache_dir()) {
            let fresh = cached.age() < cts_net::ModelCatalog::MAX_AGE;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                with(|c| c.catalog.list = Some(cached));
                catalog_loaded(&ui, None, fresh);
            });
            if fresh {
                return;
            }
        }
        let result = crate::catalog::load(force);
        let _ = weak.upgrade_in_event_loop(move |ui| match result {
            Ok(list) => {
                with(|c| c.catalog.list = Some(list));
                catalog_loaded(&ui, None, true);
            }
            Err(e) => catalog_loaded(&ui, Some(e), true),
        });
    });
}

fn catalog_loaded(ui: &AppWindow, error: Option<String>, done: bool) {
    let status = with(|c| {
        if done {
            c.catalog_busy = false;
        }
        c.catalog.status()
    })
    .unwrap_or_default();
    let state = ui.global::<SettingsState>();
    state.set_catalog_busy(!done);
    match error {
        Some(e) if status.is_empty() => {
            state.set_catalog_status(format!("Modellliste nicht verfügbar: {e}").into())
        }
        Some(e) => state.set_catalog_status(format!("{status} · Aktualisieren fehlgeschlagen: {e}").into()),
        None => state.set_catalog_status(status.into()),
    }
    // Notes under the model fields depend on the list.
    refresh(ui);
    // An open picker shows the new list.
    show_models(ui);
}
