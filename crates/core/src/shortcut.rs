//! Which app a press of a shortcut opens (`docs/ui-plan.md`, 14.4). The background process
//! acts on it; the client app shows the same rules as conflicts and hints.
//!
//! The press kind only decides between two apps on the same key: an app alone on a key
//! gets the press as it is (the assistant opens on a tap and listens while the key is
//! held), two apps split it into tap and hold.

use crate::config::{App, Config, Press, Shortcut};
use crate::hotkey::Chord;
use crate::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Copilot,
    Chord(Chord),
}

impl Key {
    /// `None` for an empty or invalid combination.
    pub fn of(shortcut: &Shortcut) -> Option<Key> {
        if shortcut.is_copilot() {
            return Some(Key::Copilot);
        }
        Chord::parse(shortcut.keys.trim()).ok().map(Key::Chord)
    }

    /// In the UI language.
    pub fn display(&self) -> String {
        match self {
            Key::Copilot => tr!("Copilot-Taste", "Copilot key").to_string(),
            Key::Chord(chord) => chord.to_string(),
        }
    }
}

/// The keys as the UI shows them; an invalid combination as it was written.
pub fn display(shortcut: &Shortcut) -> String {
    match Key::of(shortcut) {
        Some(key) => key.display(),
        None => shortcut.keys.trim().to_string(),
    }
}

/// Which app opens on a tap and which on a hold of one key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Targets {
    pub tap: Option<App>,
    pub hold: Option<App>,
}

impl Targets {
    /// The only app on the key: it gets the press as it is.
    pub fn single(&self) -> Option<App> {
        match (self.tap, self.hold) {
            (Some(a), None) | (None, Some(a)) => Some(a),
            (Some(a), Some(b)) if a == b => Some(a),
            _ => None,
        }
    }

    pub fn on_tap(&self) -> Option<App> {
        self.tap.or(self.hold)
    }

    pub fn on_hold(&self) -> Option<App> {
        self.hold.or(self.tap)
    }
}

/// Every key of the apps that are switched on, with the apps it opens. Of two apps with
/// the same key and press (only a hand-edited file has that), the first keeps it.
pub fn keymap(config: &Config) -> Vec<(Key, Targets)> {
    let mut out: Vec<(Key, Targets)> = Vec::new();
    for app in App::ALL {
        if !config.enabled(app) {
            continue;
        }
        for shortcut in config.shortcuts(app) {
            let Some(key) = Key::of(shortcut) else {
                continue;
            };
            let i = match out.iter().position(|(k, _)| *k == key) {
                Some(i) => i,
                None => {
                    out.push((key, Targets::default()));
                    out.len() - 1
                }
            };
            let slot = match shortcut.press {
                Press::Tap => &mut out[i].1.tap,
                Press::Hold => &mut out[i].1.hold,
            };
            slot.get_or_insert(app);
        }
    }
    out
}

/// Two entries with the same key and the same press; they cannot both work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clash {
    pub key: Key,
    pub press: Press,
    /// The same app twice for a duplicate entry.
    pub apps: (App, App),
}

/// Apps that are off count too, so switching one on never clashes.
pub fn clashes(lists: &[(App, &[Shortcut])]) -> Vec<Clash> {
    let entries: Vec<(App, Key, Press)> = lists
        .iter()
        .flat_map(|(app, list)| {
            list.iter()
                .filter_map(move |s| Key::of(s).map(|k| (*app, k, s.press)))
        })
        .collect();
    let mut out = Vec::new();
    for (i, a) in entries.iter().enumerate() {
        for b in &entries[i + 1..] {
            if a.1 == b.1 && a.2 == b.2 {
                out.push(Clash {
                    key: a.1,
                    press: a.2,
                    apps: (a.0, b.0),
                });
            }
        }
    }
    out
}

/// The other app on the same key with the other press, if it is switched on: tapping
/// opens one, holding the other.
pub fn partner(config: &Config, app: App, shortcut: &Shortcut) -> Option<App> {
    let key = Key::of(shortcut)?;
    let targets = keymap(config).into_iter().find(|(k, _)| *k == key)?.1;
    let other = match shortcut.press {
        Press::Tap => targets.hold,
        Press::Hold => targets.tap,
    }?;
    (other != app).then_some(other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(assistant: &[Shortcut], circle: &[Shortcut], launcher: &[Shortcut]) -> Config {
        let mut c = Config::default();
        c.assistant.shortcuts = assistant.to_vec();
        c.circle.shortcuts = circle.to_vec();
        c.launcher.shortcuts = launcher.to_vec();
        c
    }

    fn chord(text: &str) -> Key {
        Key::Chord(Chord::parse(text).unwrap())
    }

    #[test]
    fn the_defaults_split_the_copilot_key() {
        let map = keymap(&Config::default());
        let copilot = map.iter().find(|(k, _)| *k == Key::Copilot).unwrap().1;
        assert_eq!(copilot.on_tap(), Some(App::Circle));
        assert_eq!(copilot.on_hold(), Some(App::Assistant));
        assert_eq!(copilot.single(), None);
        let alt_space = map.iter().find(|(k, _)| *k == chord("Alt+Leertaste")).unwrap().1;
        assert_eq!(alt_space.single(), Some(App::Launcher));
    }

    #[test]
    fn an_app_alone_on_a_key_gets_tap_and_hold() {
        let c = config(&[Shortcut::new("Strg+Alt+K", Press::Tap)], &[], &[]);
        let t = keymap(&c)[0].1;
        assert_eq!((t.on_tap(), t.on_hold()), (Some(App::Assistant), Some(App::Assistant)));
        assert_eq!(t.single(), Some(App::Assistant));
    }

    #[test]
    fn apps_that_are_off_open_nothing_but_still_clash() {
        let mut c = Config::default();
        c.circle.enabled = false;
        let copilot = keymap(&c).into_iter().find(|(k, _)| *k == Key::Copilot).unwrap().1;
        assert_eq!(copilot.single(), Some(App::Assistant));

        c.circle.shortcuts = vec![Shortcut::copilot(Press::Hold)];
        let lists: Vec<(App, &[Shortcut])> = App::ALL.iter().map(|a| (*a, c.shortcuts(*a))).collect();
        assert_eq!(
            clashes(&lists),
            [Clash {
                key: Key::Copilot,
                press: Press::Hold,
                apps: (App::Assistant, App::Circle)
            }]
        );
    }

    #[test]
    fn same_combination_in_any_spelling_clashes() {
        let a = [Shortcut::new("Ctrl+Alt+K", Press::Tap)];
        let b = [Shortcut::new("Strg+Alt+K", Press::Tap)];
        let c = [Shortcut::new("Strg+Alt+K", Press::Hold), Shortcut::new("", Press::Tap)];
        let clash = clashes(&[(App::Assistant, &a), (App::Launcher, &b), (App::Circle, &c)]);
        assert_eq!(clash.len(), 1);
        assert_eq!(clash[0].apps, (App::Assistant, App::Launcher));
    }

    #[test]
    fn the_partner_is_the_app_with_the_other_press() {
        let c = Config::default();
        let hold = Shortcut::copilot(Press::Hold);
        assert_eq!(partner(&c, App::Assistant, &hold), Some(App::Circle));
        assert_eq!(partner(&c, App::Circle, &Shortcut::copilot(Press::Tap)), Some(App::Assistant));
        assert_eq!(partner(&c, App::Launcher, &c.launcher.shortcuts[0]), None);
        let mut off = c.clone();
        off.circle.enabled = false;
        assert_eq!(partner(&off, App::Assistant, &hold), None);
    }

    #[test]
    fn keys_read_in_both_languages() {
        let _en = crate::i18n::scoped(crate::i18n::Lang::En);
        assert_eq!(display(&Shortcut::copilot(Press::Tap)), "Copilot key");
        assert_eq!(display(&Shortcut::new("Alt+Leertaste", Press::Tap)), "Alt+Space");
        assert_eq!(display(&Shortcut::new("Hyper+Q", Press::Tap)), "Hyper+Q");
    }
}
