//! Settings: binds the [`form::Form`] to the rows on the feature tabs ([`layout`]),
//! saves through emberwick-core and tells the running background process.

pub mod form;
pub mod layout;
pub mod overrides;
pub mod schema;

use std::cell::RefCell;
use std::rc::Rc;

use emberwick_core::config::{Assistant, Config, Theme};
use emberwick_core::i18n::{self, Lang, Text};
use emberwick_core::ipc::{self, Command, IpcError};
use emberwick_core::tr;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::catalog::Catalog;
use crate::ui::{self, Severity};
use crate::{AppWindow, ListEntry, ModelRow, SettingRow, SettingsState};
use form::{Form, ModelInfo, NewProvider, Voices};
use layout::Block;
use overrides::Control;
use schema::Item;

struct Ctl {
    form: Form,
    catalog: Catalog,
    catalog_busy: bool,
    /// The rows of every block, in the order of [`Block::ALL`].
    lists: Vec<(Block, Rc<VecModel<SettingRow>>)>,
    /// Theme of the saved config, to undo a live preview.
    saved_theme: Theme,
    /// Query and kind of the model picker's list.
    picker: (String, bool),
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
    /// Speaks the samples of the voice fields; dropped once it is quiet.
    static PREVIEW: RefCell<Option<emberwick_tts::Speaker>> = const { RefCell::new(None) };
}

const SAMPLE: Text = Text::new(
    "Hallo! So klinge ich, wenn ich dir Antworten vorlese.",
    "Hello! This is how I sound when I read answers to you.",
);

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

pub fn init(ui: &AppWindow, loaded: &emberwick_core::config::Loaded) {
    let mut form = Form::new(&loaded.config);
    form.voices = Voices::installed();
    let state = ui.global::<SettingsState>();
    let lists: Vec<(Block, Rc<VecModel<SettingRow>>)> = Block::ALL
        .into_iter()
        .map(|block| {
            let rows = Rc::new(VecModel::<SettingRow>::default());
            bind(&state, block, ModelRc::from(rows.clone()));
            (block, rows)
        })
        .collect();
    if !loaded.problems.is_empty() {
        let list: Vec<String> = loaded.problems.iter().map(|p| p.to_string()).collect();
        state.set_problems(
            tr!(
                "Sie wurden durch Standardwerte ersetzt und beim nächsten Speichern korrigiert: {list}",
                "They were replaced with the defaults and will be corrected the next time you save: {list}",
                list = list.join("; ")
            )
            .into(),
        );
    }
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            form,
            catalog: Catalog::default(),
            catalog_busy: false,
            lists,
            saved_theme: loaded.config.ui.theme,
            picker: (String::new(), false),
        })
    });
    rebuild(ui);

    let w = ui.as_weak();
    state.on_toggled(move |key, on| {
        with(|c| c.form.set_bool(&key, on));
        if reshapes(&key) {
            rebuild(&w.unwrap());
        } else {
            refresh(&w.unwrap());
        }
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
        if reshapes(&key) {
            rebuild(&ui);
        } else {
            refresh(&ui);
        }
    });
    let w = ui.as_weak();
    state.on_provider_add(move |index| {
        let Some(new) = NewProvider::ALL.get(index.max(0) as usize) else {
            return;
        };
        with(|c| c.form.add_provider(*new));
        rebuild(&w.unwrap());
    });
    let w = ui.as_weak();
    state.on_provider_activate(move |index| {
        with(|c| c.form.activate(index.max(0) as usize));
        rebuild(&w.unwrap());
    });
    let w = ui.as_weak();
    state.on_provider_edit(move |index| {
        with(|c| c.form.edit(index.max(0) as usize));
        rebuild(&w.unwrap());
    });
    let w = ui.as_weak();
    state.on_foundry_setup(move |id| crate::foundry_setup::clicked(&w.unwrap(), &id));
    let w = ui.as_weak();
    state.on_provider_remove(move |index| {
        with(|c| c.form.remove_provider(index.max(0) as usize));
        rebuild(&w.unwrap());
    });
    state.on_chord_from_key(|text, ctrl, alt, shift, meta| {
        form::chord_from_key(&text, ctrl, alt, shift, meta).into()
    });
    let w = ui.as_weak();
    state.on_preview_voice(move |key| preview_voice(&w.unwrap(), &key));
    let w = ui.as_weak();
    state.on_save(move || save(&w.unwrap()));
    let w = ui.as_weak();
    state.on_discard(move || {
        with(|c| c.form.discard());
        let ui = w.unwrap();
        ui.global::<SettingsState>()
            .set_save_error(SharedString::new());
        preview_theme(&ui);
        rebuild(&ui);
    });
    let w = ui.as_weak();
    state.on_reset_defaults(move || {
        ui::confirm(
            &w.unwrap(),
            tr!("Alle Einstellungen zurücksetzen?", "Reset all settings?"),
            tr!(
                "Alle Werte werden auf die Standardeinstellungen gesetzt. Gespeichert wird erst mit „Speichern“. Die API-Schlüssel bleiben erhalten.",
                "All values go back to their defaults. Nothing is saved until you select \"Save\". Your API keys are kept."
            ),
            tr!("Zurücksetzen", "Reset"),
            "reset-settings",
        );
    });
    let w = ui.as_weak();
    state.on_filter_models(move |query, vision| filter_models(&w.unwrap(), &query, vision));
    let w = ui.as_weak();
    state.on_refresh_models(move || load_catalog(&w.unwrap(), true));

    crate::apikey::init(ui);
}

/// Shows a block's rows on its tab.
fn bind(state: &SettingsState, block: Block, rows: ModelRc<SettingRow>) {
    match block {
        Block::General => state.set_general_rows(rows),
        Block::Assistant => state.set_assistant_rows(rows),
        Block::Screen => state.set_screen_rows(rows),
        Block::ScreenShare => state.set_screen_share_rows(rows),
        Block::Speech => state.set_speech_rows(rows),
        Block::SpeechShare => state.set_speech_share_rows(rows),
        Block::Tts => state.set_tts_rows(rows),
        Block::TtsShare => state.set_tts_share_rows(rows),
        Block::WakeShare => state.set_wake_share_rows(rows),
        Block::Launcher => state.set_launcher_rows(rows),
        Block::Search => state.set_search_rows(rows),
        Block::SearchShare => state.set_search_share_rows(rows),
        Block::Photos => state.set_photos_rows(rows),
        Block::PhotosShare => state.set_photos_share_rows(rows),
    }
}

/// Called after the user confirmed the reset dialog.
pub fn reset_to_defaults(ui: &AppWindow) {
    with(|c| c.form.reset_to_defaults());
    preview_theme(ui);
    rebuild(ui);
}

/// The assistant's tab became visible: fetch the model list once, for the notes
/// under the model fields.
pub fn page_shown(ui: &AppWindow) {
    let needed = with(|c| !c.catalog.is_loaded() && !c.catalog_busy).unwrap_or(false);
    if needed {
        load_catalog(ui, false);
    }
}

/// Reads the installed voices again, when the speech output tab becomes visible or a
/// voice package arrives: the list from the start of the app may be out of date.
pub fn reread_voices(ui: &AppWindow) {
    let voices = Voices::installed();
    let changed = with(|c| {
        let changed = c.form.voices != voices;
        if changed {
            c.form.voices = voices;
        }
        changed
    })
    .unwrap_or(false);
    if changed {
        emberwick_core::info!("Stimmen neu gelesen");
        rebuild(ui);
    }
}

/// The settings with unsaved changes, if they are valid.
pub fn draft_config() -> Option<Config> {
    with(|c| c.form.config().ok()).flatten()
}

/// Picks `value` (as written in the TOML file) for the choice setting `key`, as if
/// it was chosen in its list; saved with the other changes.
pub fn choose(ui: &AppWindow, key: &str, value: &str) {
    let chosen = with(|c| {
        let Some(Control::Choice(name)) = c.form.field(key).map(|f| f.control.clone()) else {
            return false;
        };
        let Some(index) = schema::find_choice(name).and_then(|ch| ch.values.iter().position(|v| *v == value))
        else {
            return false;
        };
        c.form.set_choice(key, index);
        true
    });
    if chosen == Some(true) {
        // Built anew: a list the user picked from no longer follows its binding.
        rebuild(ui);
    }
}

/// Settings that show or hide others: the page is built anew.
fn reshapes(key: &str) -> bool {
    matches!(
        key,
        "assistant.web.enabled" | "assistant.web.engine" | "assistant.web.searxng_auth"
    ) || form::template(key) == "assistant.providers.#.local_server"
}

/// Updates the Foundry setup card in place.
pub fn refresh_setup() {
    with(|c| {
        for (_, rows) in &c.lists {
            for i in 0..rows.row_count() {
                let Some(mut row) = rows.row_data(i) else {
                    continue;
                };
                if row.kind != 13 {
                    continue;
                }
                let before = row.clone();
                crate::foundry_setup::fill_row(&mut row, &before.key);
                if row != before {
                    rows.set_row_data(i, row);
                }
            }
        }
    });
}

/// Foundry Local is set up: entry `id` uses it and answers (still unsaved).
pub fn foundry_ready(ui: &AppWindow, id: &str) {
    let changed = with(|c| {
        let before = (c.form.providers(), c.form.active_index());
        c.form.foundry_ready(id);
        before != (c.form.providers(), c.form.active_index())
    });
    // Built anew only if the entry changed: that jumps back to the top.
    if changed == Some(true) {
        rebuild(ui);
    } else {
        refresh_setup();
    }
}

/// The provider with `id` as currently edited, for its key card.
pub fn provider(id: &str) -> Option<emberwick_core::config::Provider> {
    with(|c| c.form.providers().into_iter().find(|p| p.id == id)).flatten()
}

/// Updates the API key cards after a key was stored, removed or checked.
pub fn refresh_keys() {
    with(|c| {
        for (_, rows) in &c.lists {
            for i in 0..rows.row_count() {
                let Some(mut row) = rows.row_data(i) else {
                    continue;
                };
                if row.kind != 9 {
                    continue;
                }
                let Some(slot) = crate::apikey::Slot::parse(&row.key, |id| {
                    c.form.providers().into_iter().find(|p| p.id == id)
                }) else {
                    continue;
                };
                let before = row.clone();
                crate::apikey::fill_row(&mut row, &slot);
                if row != before {
                    rows.set_row_data(i, row);
                }
            }
        }
    });
}

/// Shows the page in the current language after it changed.
pub fn relabel(ui: &AppWindow) {
    with(|c| c.form.relabel());
    rebuild(ui);
    let status = with(|c| c.catalog.status()).unwrap_or_default();
    ui.global::<SettingsState>()
        .set_catalog_status(status.into());
}

/// Unsaved changes, to warn before closing.
/// Settings another page saved: `paths` of `config` replace the form's values.
pub fn adopt(ui: &AppWindow, config: &Config, paths: &[&str]) {
    let done = with(|c| {
        for p in paths {
            c.form.adopt(config, p);
        }
    });
    if done.is_some() {
        refresh(ui);
    }
}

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
        Item::SubSection { key, title } => {
            row.kind = 8;
            row.label = match form.editing_provider() {
                Some(p) if key == schema::PROVIDER => tr!(
                    "Einstellungen für „{name}“",
                    "Settings for \"{name}\"",
                    name = p.display_name()
                ),
                _ => title.clone(),
            }
            .into();
        }
        Item::ApiKey(card) => {
            let slot = match card {
                schema::KeyCard::Provider => form.editing_provider().map(crate::apikey::Slot::Provider),
                schema::KeyCard::Brave => Some(crate::apikey::Slot::Brave),
                schema::KeyCard::Tavily => Some(crate::apikey::Slot::Tavily),
                schema::KeyCard::Searxng => Some(crate::apikey::Slot::Searxng),
            };
            if let Some(slot) = slot {
                crate::apikey::fill_row(&mut row, &slot);
            }
        }
        Item::Providers => provider_rows(&mut row, form),
        Item::FoundrySetup => {
            let id = form.editing_provider().map(|p| p.id).unwrap_or_default();
            crate::foundry_setup::fill_row(&mut row, &id);
        }
        Item::Field(field) => {
            let field = &form.field(&form.concrete(&field.path)).unwrap_or_else(|| field.clone());
            row.key = form.concrete(&field.path).into();
            row.label = field.label.as_str().into();
            row.help = field.help.as_str().into();
            row.glyph = field.glyph.into();
            match &field.control {
                Control::Switch => row.kind = 1,
                Control::Choice(name) => {
                    row.kind = 2;
                    let labels: Vec<SharedString> = schema::choice_options(name)
                        .into_iter()
                        .map(|(_, label)| SharedString::from(label))
                        .collect();
                    row.choices = ModelRc::new(VecModel::from(labels));
                }
                Control::Text {
                    placeholder,
                    multiline,
                } => {
                    row.kind = if *multiline { 4 } else { 3 };
                    row.placeholder = placeholder.get().into();
                }
                Control::Number { unit, .. } => {
                    row.kind = 5;
                    row.unit = unit.get().into();
                }
                Control::Hotkey => row.kind = 6,
                Control::Model { vision } => {
                    row.kind = 7;
                    row.unit = if *vision {
                        "vision".into()
                    } else {
                        SharedString::new()
                    };
                    row.placeholder = if *vision {
                        tr!("leer = Sprachmodell", "empty = language model").into()
                    } else {
                        tr!("anbieter/modell", "provider/model").into()
                    };
                }
                Control::Language => {
                    row.kind = 3;
                    row.placeholder = tr!("leer = automatisch", "empty = automatic").into();
                }
                Control::Price => {
                    row.kind = 10;
                    row.unit = tr!("$ / Mio.", "$ / M").into();
                    row.placeholder = tr!("unbekannt", "unknown").into();
                }
                Control::Voice(lang) => {
                    row.kind = 11;
                    let labels: Vec<SharedString> = form
                        .voices
                        .options(*lang)
                        .into_iter()
                        .map(|(_, label)| SharedString::from(label))
                        .collect();
                    row.choices = ModelRc::new(VecModel::from(labels));
                }
            }
            apply(&mut row, &form.row(&form.concrete(&field.path), models));
        }
    }
    row
}

/// The provider list card (kind 12): `entries` are the providers, `choices` what
/// can be added.
fn provider_rows(row: &mut SettingRow, form: &Form) {
    row.kind = 12;
    row.key = "assistant.providers".into();
    row.label = tr!("KI-Anbieter", "AI providers").into();
    row.help = tr!(
        "Der ausgewählte Anbieter beantwortet deine Fragen. Wer entfernt wird, verliert beim Speichern auch seinen API-Schlüssel.",
        "The selected provider answers your questions. Removing one also deletes its API key when you save."
    )
    .into();
    let active = form.active_index();
    let editing = form.editing();
    let entries: Vec<ListEntry> = form
        .providers()
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut detail = Vec::new();
            if p.kind.label() != p.display_name() {
                detail.push(p.kind.label().to_string());
            }
            if !p.chat_model().is_empty() {
                detail.push(p.chat_model().to_string());
            }
            if p.local_server() != emberwick_core::config::LocalServer::None
                || (p.kind.has_base_url() && emberwick_net::foundry::loopback_port(&p.base_url).is_some())
            {
                detail.push(tr!("auf diesem Gerät", "on this device").to_string());
            }
            ListEntry {
                title: p.display_name().into(),
                detail: detail.join(" · ").into(),
                active: active == Some(i),
                editing: editing == Some(i),
            }
        })
        .collect();
    row.entries = ModelRc::new(VecModel::from(entries));
    let options: Vec<SharedString> = NewProvider::ALL.iter().map(|n| n.label().into()).collect();
    row.choices = ModelRc::new(VecModel::from(options));
}

fn apply(row: &mut SettingRow, state: &form::RowState) {
    row.checked = state.checked;
    row.text = state.text.as_str().into();
    row.choice = state.choice;
    row.error = state.error.as_str().into();
    row.note = state.note.as_str().into();
    row.note_kind = state.note_kind;
}

/// The rows of one block: its items in schema order. A share block starts with a
/// heading that says what its switch does, instead of the module's sub-section.
fn block_rows(block: Block, form: &Form, models: &dyn ModelInfo) -> Vec<SettingRow> {
    let mut rows = Vec::new();
    if block.is_share() {
        rows.push(SettingRow {
            kind: 0,
            label: emberwick_core::app::RUNTIME_DISPLAY_NAME.into(),
            help: block.share_help().into(),
            ..SettingRow::default()
        });
    }
    rows.extend(
        form.items
            .iter()
            .filter(|item| form.is_shown(item) && layout::blocks(item).contains(&block))
            .filter(|item| !(block.is_share() && matches!(item, Item::SubSection { .. })))
            .map(|item| row_for(item, form, models)),
    );
    rows
}

/// Replaces all rows; used when values change other than by typing, since a
/// LineEdit no longer follows its binding once the user typed into it.
fn rebuild(ui: &AppWindow) {
    with(|c| {
        for (block, rows) in &c.lists {
            rows.set_vec(block_rows(*block, &c.form, &c.catalog));
        }
    });
    update_flags(ui);
}

/// Updates errors and notes in place, touching only rows that changed.
fn refresh(ui: &AppWindow) {
    with(|c| {
        for (_, rows) in &c.lists {
            for i in 0..rows.row_count() {
                let Some(mut row) = rows.row_data(i) else {
                    continue;
                };
                if !matches!(row.kind, 1..=7 | 10 | 11) {
                    continue;
                }
                let state = c.form.row(&row.key, &c.catalog);
                let before = row.clone();
                // A field the user typed into no longer follows its binding, so this
                // only matters when the page is built again from the rows.
                apply(&mut row, &state);
                if row != before {
                    rows.set_row_data(i, row);
                }
            }
        }
    });
    update_flags(ui);
}

fn update_flags(ui: &AppWindow) {
    let (dirty, errors) =
        with(|c| (c.form.is_dirty(), c.form.has_errors(&c.catalog))).unwrap_or((false, false));
    let state = ui.global::<SettingsState>();
    state.set_dirty(dirty);
    state.set_has_errors(errors);
    // Which model variant is in use follows the unsaved choice.
    crate::models_page::settings_changed();
}

/// Reads a sample sentence with the voice and rate currently in the form.
fn preview_voice(ui: &AppWindow, key: &str) {
    let lang = match key {
        "assistant.voice_de" => Lang::De,
        "assistant.voice_en" => Lang::En,
        _ => return,
    };
    let Some((voice, rate)) = with(|c| {
        let voice = c.form.str_value(key).trim().to_string();
        let rate = c
            .form
            .value("assistant.speech_rate")
            .and_then(|v| v.as_integer())
            .unwrap_or(100);
        (voice, rate)
    }) else {
        return;
    };
    let rate = Assistant::rate_factor(rate.clamp(0, u32::MAX as i64) as u32);
    // The local voices run only in the runtime; the default voice is one of them once
    // they are installed.
    let local = if voice.is_empty() {
        emberwick_tts::default_voice(lang)
            .ok()
            .flatten()
            .is_some_and(|v| v.engine == emberwick_tts::pocket::ENGINE)
    } else {
        emberwick_tts::pocket::parse_voice_id(&voice).is_some()
    };
    if local {
        PREVIEW.with(|p| {
            if let Some(s) = p.borrow().as_ref() {
                s.stop_all(emberwick_tts::Reason::Replaced);
            }
        });
        preview_in_runtime(ui, SAMPLE.of(lang), &voice, lang, rate);
        return;
    }
    let req = emberwick_tts::Request {
        lang: Some(lang),
        voice_de: Some(voice.clone()),
        voice_en: Some(voice),
        prosody: emberwick_tts::Prosody {
            rate,
            volume: 1.0,
        },
        ..Default::default()
    };
    PREVIEW.with(|p| {
        let mut p = p.borrow_mut();
        if p.is_none() {
            let weak = ui.as_weak();
            let events = move |e: emberwick_tts::Event| {
                let emberwick_tts::Event::Done { reason, .. } = e else {
                    return;
                };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if let emberwick_tts::Reason::Error(e) = reason {
                        ui::toast(&ui, &e, Severity::Warning);
                    }
                    release_preview();
                });
            };
            match emberwick_tts::speaker(events) {
                Ok(s) => *p = Some(s),
                Err(e) => {
                    ui::toast(ui, &e.to_string(), Severity::Warning);
                    return;
                }
            }
        }
        if let Some(speaker) = p.as_ref() {
            speaker.stop_all(emberwick_tts::Reason::Replaced);
            speaker.speak(SAMPLE.of(lang), true, req);
        }
    });
}

/// The preview reading in the runtime; set to stop it when another one starts.
static RUNTIME_PREVIEW: std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
    std::sync::Mutex::new(None);

/// Reads `text` with a local voice through the runtime (started if needed). The
/// connection ends with the reading, which stops it if it is still going.
fn preview_in_runtime(ui: &AppWindow, text: &str, voice: &str, lang: Lang, rate: f32) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, PoisonError};
    use emberwick_runtime_client::Client;
    use emberwick_runtime_client::protocol::method;

    let stop = Arc::new(AtomicBool::new(false));
    if let Some(old) = RUNTIME_PREVIEW
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace(stop.clone())
    {
        old.store(true, Ordering::Relaxed);
    }
    let mut params = serde_json::json!({
        "text": text,
        "format": "text",
        "lang": lang.code(),
        "rate": rate,
    });
    if !voice.is_empty() {
        params["voice"] = voice.into();
    }
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("voice-preview".into())
        .spawn(move || {
            let fail = |e: String| {
                let _ = weak.upgrade_in_event_loop(move |ui| ui::toast(&ui, &e, Severity::Warning));
            };
            let mut client = match Client::connect() {
                Ok(c) => c,
                Err(e) => return fail(e.to_string()),
            };
            let _ = client.hello(emberwick_core::app::RUNTIME_CLIENT_NAME);
            if let Err(e) = client.call(method::TTS_SPEAK, params) {
                return fail(e.to_string());
            }
            // Polled, so a newer preview can end this one by closing the connection.
            while !stop.load(Ordering::Relaxed) {
                match client.poll_notifications() {
                    Ok(notes) => {
                        if let Some(n) = notes.iter().find(|n| n.method == method::TTS_DONE) {
                            if let Some(e) = n.params["error"].as_str() {
                                fail(e.to_string());
                            }
                            return;
                        }
                    }
                    Err(e) => return fail(e.to_string()),
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
    if let Err(e) = spawned {
        ui::toast(ui, &e.to_string(), Severity::Warning);
    }
}

fn release_preview() {
    PREVIEW.with(|p| {
        let quiet = p.borrow().as_ref().is_some_and(|s| !s.is_speaking());
        if quiet {
            // Dropped outside the borrow: it waits for its threads.
            let speaker = p.borrow_mut().take();
            drop(speaker);
        }
    });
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
    let result = with(|c| -> Result<(Config, Vec<String>), String> {
        if c.form.has_errors(&c.catalog) {
            return Err(tr!(
                "Bitte zuerst die markierten Eingaben korrigieren.",
                "Please fix the highlighted entries first."
            )
            .into());
        }
        let config = c.form.config()?;
        let removed = c.form.removed_providers();
        save_config(&config)?;
        c.form.mark_saved();
        c.saved_theme = config.ui.theme;
        Ok((config, removed))
    });
    match result {
        Some(Ok((config, removed))) => {
            for id in removed {
                crate::apikey::forget_provider(&id);
            }
            state.set_save_error(SharedString::new());
            state.set_problems(SharedString::new());
            update_flags(ui);
            let lang = i18n::resolve(config.general.language);
            if lang != i18n::lang() && i18n::from_args().is_none() {
                crate::ui::set_language(ui, lang);
            }
            notify_daemon(ui);
            crate::history::set_extended(ui, config.assistant.extended_metadata);
            crate::search_page::config_saved(ui);
        }
        Some(Err(e)) => state.set_save_error(e.into()),
        None => {}
    }
}

fn save_config(config: &Config) -> Result<(), String> {
    let path = emberwick_core::paths::config_file();
    config.save_to(&path).map_err(|e| {
        emberwick_core::error!("Einstellungen nicht gespeichert: {e}");
        tr!("Speichern fehlgeschlagen: {e}", "Couldn't save: {e}", e = e)
    })?;
    emberwick_core::info!("Einstellungen gespeichert");
    Ok(())
}

/// The background process reloads its settings on `ConfigChanged`. Sent from a
/// thread because a busy receiver may take up to the IPC timeout.
fn notify_daemon(ui: &AppWindow) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        // A run with its own data folder leaves the user's background process alone.
        let result = if crate::daemon::ours() {
            ipc::send_to_daemon(Command::ConfigChanged)
        } else {
            Err(IpcError::NotRunning)
        };
        let app = emberwick_core::app::DISPLAY_NAME;
        let _ = weak.upgrade_in_event_loop(move |ui| match result {
            Ok(()) => ui::toast(&ui, tr!("Gespeichert.", "Saved."), Severity::Success),
            Err(IpcError::NotRunning) => ui::toast_with_action(
                &ui,
                &tr!(
                    "Gespeichert. {app} läuft gerade nicht im Hintergrund, deshalb reagieren Tastenkürzel und Weckwort nicht.",
                    "Saved. {app} isn't running in the background, so shortcuts and the wake word don't respond.",
                    app = app
                ),
                Severity::Warning,
                tr!("Starten", "Start"),
                crate::daemon::START,
            ),
            Err(e) => {
                emberwick_core::warn!("ConfigChanged nicht zugestellt: {e}");
                ui::toast(
                    &ui,
                    &tr!(
                        "Gespeichert, aber {app} hat im Hintergrund nicht reagiert ({e}). Die Änderungen gelten nach einem Neustart.",
                        "Saved, but {app} didn't respond in the background ({e}). The changes apply after a restart.",
                        app = app,
                        e = e
                    ),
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
        state.set_catalog_status(tr!("Wird aktualisiert …", "Refreshing…").into());
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        // A cached list shows up at once even if the refresh needs the network.
        if !force
            && let Some(cached) = emberwick_net::ModelCatalog::cached(&crate::catalog::cache_dir())
        {
            let fresh = cached.age() < emberwick_net::ModelCatalog::MAX_AGE;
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
        Some(e) if status.is_empty() => state.set_catalog_status(
            tr!(
                "Modellliste nicht verfügbar: {e}",
                "Model list unavailable: {e}",
                e = e
            )
            .into(),
        ),
        Some(e) => state.set_catalog_status(
            tr!(
                "{status} · Aktualisieren fehlgeschlagen: {e}",
                "{status} · Couldn't refresh: {e}",
                status = status,
                e = e
            )
            .into(),
        ),
        None => state.set_catalog_status(status.into()),
    }
    // Notes under the model fields depend on the list.
    refresh(ui);
    // An open picker shows the new list.
    show_models(ui);
}
