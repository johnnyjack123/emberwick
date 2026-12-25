//! "Öffnen mit: …  Ändern ›" on the pages of the assistant, the screen search and the
//! quick search (`docs/ui-plan.md`, 4.2): the shortcuts stay in one place, Allgemein,
//! since the Copilot key and the extra shortcut share their actions between the apps and
//! conflicts only show there. Each page says what opens it.

use emberwick_core::config::{Config, HotkeyAction, KeyAction};
use emberwick_core::{hotkey, tr};
use slint::ComponentHandle;

use crate::{AppState, AppWindow, OpenWith};

pub fn init(ui: &AppWindow) {
    let w = ui.as_weak();
    ui.global::<OpenWith>().on_change(move || {
        let Some(ui) = w.upgrade() else { return };
        ui.global::<AppState>().set_page(crate::page::GENERAL);
        crate::page_changed(&ui, crate::page::GENERAL);
    });
}

/// After a change of the settings (also unsaved ones: the page says what the form holds).
pub fn show(ui: &AppWindow, config: &Config) {
    let state = ui.global::<OpenWith>();
    let set = |now: slint::SharedString, text: String| (now != text.as_str()).then_some(text);
    if let Some(t) = set(state.get_assistant(), line(&assistant(config))) {
        state.set_assistant(t.into());
    }
    if let Some(t) = set(state.get_screen(), line(&screen(config))) {
        state.set_screen(t.into());
    }
    if let Some(t) = set(state.get_launcher(), line(&launcher(config))) {
        state.set_launcher(t.into());
    }
}

fn line(ways: &[String]) -> String {
    if ways.is_empty() {
        tr!("Öffnen mit: nichts eingestellt", "Open with: nothing set").into()
    } else {
        tr!("Öffnen mit: {ways}", "Open with: {ways}", ways = ways.join(" · "))
    }
}

/// What opens the assistant: the Copilot key, the extra shortcut, the wake word.
pub fn assistant(c: &Config) -> Vec<String> {
    let mut out = keys(c, KeyAction::Assistant, HotkeyAction::Assistant);
    if c.wakeword.enabled && !c.wakeword.phrase.trim().is_empty() {
        out.push(tr!("Weckwort „{phrase}“", "Wake word \"{phrase}\"", phrase = c.wakeword.phrase.trim()));
    }
    out
}

pub fn screen(c: &Config) -> Vec<String> {
    keys(c, KeyAction::Circle, HotkeyAction::Circle)
}

pub fn launcher(c: &Config) -> Vec<String> {
    let keys = c.launcher.hotkey.trim();
    if c.launcher.enabled && !keys.is_empty() {
        vec![hotkey::display(keys)]
    } else {
        Vec::new()
    }
}

/// The Copilot key and the extra shortcut, where they start `key` (tap or hold).
fn keys(c: &Config, key: KeyAction, shortcut: HotkeyAction) -> Vec<String> {
    let h = &c.hotkeys;
    let how = |name: &str| -> Option<String> {
        match (h.tap_action == key, h.hold_action == key) {
            (true, true) => Some(name.to_string()),
            (true, false) => Some(tr!("{name} (kurz drücken)", "{name} (tap)", name = name)),
            (false, true) => Some(tr!("{name} (gedrückt halten)", "{name} (hold)", name = name)),
            (false, false) => None,
        }
    };
    let mut out = Vec::new();
    if h.copilot_key
        && let Some(way) = how(tr!("Copilot-Taste", "Copilot key"))
    {
        out.push(way);
    }
    let extra = h.extra_hotkey.trim();
    if !extra.is_empty() {
        let name = hotkey::display(extra);
        match h.extra_hotkey_action {
            a if a == shortcut => out.push(name),
            HotkeyAction::LikeCopilot => out.extend(how(&name)),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::i18n::{Lang, scoped};

    #[test]
    fn each_app_says_what_opens_it() {
        let _de = scoped(Lang::De);
        let mut c = Config::default();
        c.hotkeys.copilot_key = true;
        c.hotkeys.tap_action = KeyAction::Assistant;
        c.hotkeys.hold_action = KeyAction::Circle;
        c.hotkeys.extra_hotkey = String::new();
        c.wakeword.enabled = true;
        c.wakeword.phrase = "Hey Jarvis".into();
        assert_eq!(assistant(&c), ["Copilot-Taste (kurz drücken)", "Weckwort „Hey Jarvis“"]);
        assert_eq!(screen(&c), ["Copilot-Taste (gedrückt halten)"]);
        assert_eq!(line(&screen(&c)), "Öffnen mit: Copilot-Taste (gedrückt halten)");

        c.hotkeys.extra_hotkey = "Ctrl+Shift+K".into();
        c.hotkeys.extra_hotkey_action = HotkeyAction::LikeCopilot;
        assert_eq!(screen(&c)[1], format!("{} (gedrückt halten)", hotkey::display("Ctrl+Shift+K")));
        c.hotkeys.extra_hotkey_action = HotkeyAction::Circle;
        assert_eq!(screen(&c)[1], hotkey::display("Ctrl+Shift+K"));
        assert_eq!(assistant(&c).len(), 2);

        c.hotkeys.copilot_key = false;
        c.wakeword.enabled = false;
        c.hotkeys.extra_hotkey.clear();
        assert!(assistant(&c).is_empty());
        assert_eq!(line(&assistant(&c)), "Öffnen mit: nichts eingestellt");

        c.launcher.enabled = true;
        c.launcher.hotkey = "Alt+Space".into();
        assert_eq!(launcher(&c), [hotkey::display("Alt+Space")]);
        c.launcher.enabled = false;
        assert!(launcher(&c).is_empty());
    }

    #[test]
    fn both_languages() {
        let mut c = Config::default();
        c.hotkeys.copilot_key = true;
        c.hotkeys.tap_action = KeyAction::Assistant;
        c.hotkeys.hold_action = KeyAction::Assistant;
        let _en = scoped(Lang::En);
        assert_eq!(assistant(&c)[0], "Copilot key");
        assert!(line(&[]).starts_with("Open with"));
    }
}
