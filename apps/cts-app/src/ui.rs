//! Toasts and the confirmation dialog, shared by all pages.

use std::time::Duration;

use slint::{ComponentHandle, SharedString, Timer, TimerMode};

use crate::{AppState, AppWindow};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
    let state = ui.global::<AppState>();
    state.set_toast(text.into());
    state.set_toast_severity(severity as i32);
    // Problems stay longer: they usually need reading.
    let secs = if severity >= Severity::Warning { 10 } else { 4 };
    let weak = ui.as_weak();
    TOAST_TIMER.with(|t| {
        t.start(TimerMode::SingleShot, Duration::from_secs(secs), move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_toast(SharedString::new());
            }
        })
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
