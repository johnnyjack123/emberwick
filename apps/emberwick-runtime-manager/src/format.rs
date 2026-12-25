//! Texts the windows show, from what the runtime reports.

use std::time::Duration;

use emberwick_core::time::LocalTime;
use emberwick_core::{app, tr};

/// "1:54"
pub fn countdown(left: Duration) -> String {
    let s = left.as_secs_f64().ceil() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The name a program gave in `runtime.hello`, or a stand-in when it gave none. Our own
/// programs introduce themselves with technical names (older builds in lower case); they
/// show under the names the user knows.
pub fn app_name(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        tr!("Ein Programm", "A program").to_string()
    } else if name.eq_ignore_ascii_case(app::RUNTIME_CLIENT_NAME) {
        app::DISPLAY_NAME.to_string()
    } else if name.eq_ignore_ascii_case(app::RUNTIME_MANAGER_CLIENT_NAME) {
        app::RUNTIME_DISPLAY_NAME.to_string()
    } else {
        name.to_string()
    }
}

/// "24.12.2026, 14:05"
pub fn when(ms: i64) -> String {
    LocalTime::from_unix_ms(ms).display()
}

/// Thousands separators of the UI language.
pub fn count(n: u64) -> String {
    emberwick_core::i18n::int(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdowns_round_up() {
        assert_eq!(countdown(Duration::from_millis(119_001)), "2:00");
        assert_eq!(countdown(Duration::from_secs(114)), "1:54");
        assert_eq!(countdown(Duration::from_millis(400)), "0:01");
        assert_eq!(countdown(Duration::ZERO), "0:00");
    }

    #[test]
    fn nameless_programs_get_a_stand_in() {
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(app_name("  "), "Ein Programm");
        assert_eq!(app_name("obsidian"), "obsidian");
    }

    #[test]
    fn own_programs_show_under_their_product_names() {
        assert_eq!(app_name(app::RUNTIME_CLIENT_NAME), app::DISPLAY_NAME);
        assert_eq!(app_name(&app::RUNTIME_CLIENT_NAME.to_lowercase()), app::DISPLAY_NAME);
        assert_eq!(app_name(app::RUNTIME_MANAGER_CLIENT_NAME), app::RUNTIME_DISPLAY_NAME);
        assert_eq!(app_name("emberwick-notes"), "emberwick-notes");
    }
}
