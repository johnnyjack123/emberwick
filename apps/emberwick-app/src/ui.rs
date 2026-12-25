//! Toasts, the confirmation dialog and the UI language, shared by all pages.

use std::time::Duration;

use emberwick_core::i18n::{self, Lang};
use slint::{ComponentHandle, SharedString, Timer, TimerMode};

use crate::{AppState, AppWindow, Names};

/// Selects the bundled Slint translation of the process language and sets the
/// names from emberwick-core: the product names, the same in every language, and
/// the names of the features.
pub fn apply_language(ui: &AppWindow) {
    // German is the source language of the .slint files, so it has no bundle.
    let code = match i18n::lang() {
        Lang::De => "",
        Lang::En => "en",
    };
    if let Err(e) = slint::select_bundled_translation(code) {
        emberwick_core::warn!("Slint-Übersetzung „{code}“ nicht verfügbar: {e}");
    }
    use emberwick_core::app;
    let names = ui.global::<Names>();
    names.set_app(app::DISPLAY_NAME.into());
    names.set_runtime(app::RUNTIME_DISPLAY_NAME.into());
    names.set_assistant(app::ASSISTANT.get().into());
    names.set_screen_search(app::SCREEN_SEARCH.get().into());
    names.set_launcher(app::LAUNCHER.get().into());
    names.set_explorer_command(app::explorer_command_title().into());
}

/// Switches the running app to `lang` after the setting was saved.
pub fn set_language(ui: &AppWindow, lang: Lang) {
    emberwick_core::info!("Sprache: {}", lang.code());
    i18n::set(lang);
    apply_language(ui);
    crate::settings::relabel(ui);
    crate::history::relabel(ui);
    crate::needs::refresh(ui);
    crate::info::refresh(ui);
    crate::search_page::relabel(ui);
    crate::local_model::relabel(ui);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info = 0,
    Success = 1,
    Warning = 2,
    Error = 3,
}

thread_local! {
    static TOAST_TIMER: Timer = Timer::default();
}

/// Shows a message at the bottom of the content area for a few seconds.
pub fn toast(ui: &AppWindow, text: &str, severity: Severity) {
    toast_with_action(ui, text, severity, "", "");
}

/// A toast with a button: `label` on it, `id` back in `toast-action-clicked`.
pub fn toast_with_action(ui: &AppWindow, text: &str, severity: Severity, label: &str, id: &str) {
    let state = ui.global::<AppState>();
    state.set_toast(text.into());
    state.set_toast_severity(severity as i32);
    state.set_toast_action(label.into());
    state.set_toast_action_id(id.into());
    // Problems stay longer: they usually need reading; so does a button.
    let secs = if severity >= Severity::Warning || !label.is_empty() {
        10
    } else {
        4
    };
    let weak = ui.as_weak();
    TOAST_TIMER.with(|t| {
        t.start(
            TimerMode::SingleShot,
            Duration::from_secs(secs),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<AppState>().set_toast(SharedString::new());
                }
            },
        )
    });
}

pub fn dismiss_toast(ui: &AppWindow) {
    TOAST_TIMER.with(Timer::stop);
    ui.global::<AppState>().set_toast(SharedString::new());
}

/// Asks before a destructive action; `action` comes back in `dialog-confirmed`.
pub fn confirm(ui: &AppWindow, title: &str, text: &str, confirm: &str, action: &str) {
    let state = ui.global::<AppState>();
    state.set_dialog_title(title.into());
    state.set_dialog_text(text.into());
    state.set_dialog_confirm(confirm.into());
    state.set_dialog_action(action.into());
    state.set_dialog_open(true);
}

pub fn close_dialog(ui: &AppWindow) {
    ui.global::<AppState>().set_dialog_open(false);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    /// `@tr("…")` texts of the .slint files.
    fn slint_texts() -> Vec<String> {
        use emberwick_core::files;
        files::init_for_tests();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        // The shared widgets' texts are translated in this app's .po file as well.
        let shared = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/fluent/ui");
        let mut out = Vec::new();
        for entry in files::list_dir(dir).unwrap().into_iter().chain(files::list_dir(shared).unwrap()) {
            let src = files::read_to_string(entry.path).unwrap();
            for part in src.split("@tr(\"").skip(1) {
                let end = part.find('"').expect("closing quote");
                out.push(part[..end].to_string());
            }
        }
        out
    }

    /// msgid → msgstr of the English .po file (one-line entries only).
    fn po_entries() -> BTreeMap<String, String> {
        let po = include_str!("../translations/en/LC_MESSAGES/emberwick-app.po");
        let mut out = BTreeMap::new();
        let mut id: Option<String> = None;
        for line in po.lines() {
            let quoted = |prefix: &str| {
                line.strip_prefix(prefix)
                    .map(|rest| rest.trim().trim_matches('"').replace("\\\"", "\""))
            };
            if let Some(m) = quoted("msgid ") {
                id = Some(m);
            } else if let (Some(s), Some(m)) = (quoted("msgstr "), id.take()) {
                out.insert(m, s);
            }
        }
        out.remove("");
        out
    }

    #[test]
    fn every_slint_text_has_an_english_translation() {
        let texts = slint_texts();
        let po = po_entries();
        assert!(texts.len() > 50, "{}", texts.len());
        for t in &texts {
            let en = po.get(t).unwrap_or_else(|| panic!("no English for „{t}“"));
            assert!(!en.is_empty(), "empty English for „{t}“");
            assert_eq!(
                t.matches("{}").count(),
                en.matches("{}").count(),
                "placeholders of „{t}“"
            );
        }
        for id in po.keys() {
            assert!(
                texts.contains(id),
                "„{id}“ in the .po file is not used any more"
            );
        }
    }
}
