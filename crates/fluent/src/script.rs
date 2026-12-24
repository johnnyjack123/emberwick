//! Development aid: drives an (off-screen) window with synthetic input and takes
//! snapshots, so pages, dialogs and popups can be reviewed without a visible
//! window and without touching the real mouse or keyboard.
//!
//! `--do "wait:800;click:400,120;type:Rezept;key:enter;scroll:600,400,-500;snap:out/a.jpg"`
//! Coordinates are logical pixels of the window. `key:` also takes chords such as
//! `key:ctrl+alt+space`: the keys are pressed in order and released in reverse.

use std::path::{Path, PathBuf};
use std::time::Duration;

use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, SharedString, Timer};

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Wait(u64),
    Click(f32, f32),
    /// Position and vertical wheel delta (negative scrolls down).
    Scroll(f32, f32, f32),
    Type(String),
    /// Keys pressed in order and released in reverse, e.g. Control, Alt, space.
    Keys(Vec<SharedString>),
    Snap(PathBuf),
    /// Second half of a click; inserted by the runner, not parsed.
    Release(f32, f32),
}

/// Writes a snapshot of the window to the file.
pub type Snapshot = fn(&slint::Window, &Path) -> Result<(), String>;

fn key(name: &str) -> Result<SharedString, String> {
    Ok(match name {
        "enter" => Key::Return.into(),
        "esc" => Key::Escape.into(),
        "tab" => Key::Tab.into(),
        "backspace" => Key::Backspace.into(),
        "down" => Key::DownArrow.into(),
        "up" => Key::UpArrow.into(),
        "end" => Key::End.into(),
        "home" => Key::Home.into(),
        "space" => " ".into(),
        "ctrl" => Key::Control.into(),
        "alt" => Key::Alt.into(),
        "shift" => Key::Shift.into(),
        "win" => Key::Meta.into(),
        other if other.chars().count() == 1 => other.into(),
        other => return Err(format!("unbekannte Taste: {other}")),
    })
}

pub fn parse(script: &str) -> Result<Vec<Step>, String> {
    let nums = |s: &str| -> Result<Vec<f32>, String> {
        s.split(',')
            .map(|n| {
                n.trim()
                    .parse::<f32>()
                    .map_err(|_| format!("keine Zahl: {n}"))
            })
            .collect()
    };
    script
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|step| {
            let (cmd, arg) = step.split_once(':').unwrap_or((step, ""));
            Ok(match cmd {
                "wait" => Step::Wait(arg.parse().map_err(|_| format!("keine Zahl: {arg}"))?),
                "click" => match nums(arg)?[..] {
                    [x, y] => Step::Click(x, y),
                    _ => return Err(format!("click braucht x,y: {arg}")),
                },
                "scroll" => match nums(arg)?[..] {
                    [x, y, dy] => Step::Scroll(x, y, dy),
                    _ => return Err(format!("scroll braucht x,y,dy: {arg}")),
                },
                "type" => Step::Type(arg.to_string()),
                "key" => Step::Keys(arg.split('+').map(key).collect::<Result<_, _>>()?),
                "snap" => Step::Snap(PathBuf::from(arg)),
                other => return Err(format!("unbekannter Schritt: {other}")),
            })
        })
        .collect()
}

/// Runs the steps one after another on the UI thread, then ends the event loop.
pub fn run<C: ComponentHandle + 'static>(ui: &C, steps: Vec<Step>, snap: Snapshot) {
    // The off-screen window is never activated, and Slint only gives keyboard
    // focus to text fields of an active window. This only changes Slint's view.
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    next(ui.as_weak(), steps, 0, snap);
}

fn next<C: ComponentHandle + 'static>(
    weak: slint::Weak<C>,
    mut steps: Vec<Step>,
    i: usize,
    snap: Snapshot,
) {
    let Some(ui) = weak.upgrade() else { return };
    let Some(step) = steps.get(i).cloned() else {
        let _ = slint::quit_event_loop();
        return;
    };
    let window = ui.window();
    let mut delay = 120;
    match step {
        Step::Wait(ms) => delay = ms,
        Step::Click(x, y) => {
            let position = LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            // Held like a real click, longer than the 100 ms a list (Flickable) holds
            // a press back before passing it on to its rows.
            steps.insert(i + 1, Step::Release(x, y));
            delay = 150;
        }
        Step::Release(x, y) => {
            window.dispatch_event(WindowEvent::PointerReleased {
                position: LogicalPosition::new(x, y),
                button: PointerEventButton::Left,
            });
        }
        Step::Scroll(x, y, dy) => {
            let position = LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerScrolled {
                position,
                delta_x: 0.0,
                delta_y: dy,
            });
            delay = 400;
        }
        Step::Type(text) => {
            for c in text.chars() {
                let text = SharedString::from(c.to_string());
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
            }
        }
        Step::Keys(keys) => {
            for text in &keys {
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            }
            for text in keys.into_iter().rev() {
                window.dispatch_event(WindowEvent::KeyReleased { text });
            }
        }
        Step::Snap(path) => {
            if let Err(e) = snap(window, &path) {
                emberwick_core::error!("Schnappschuss fehlgeschlagen: {e}");
            }
        }
    }
    Timer::single_shot(Duration::from_millis(delay), move || {
        next(weak, steps, i + 1, snap)
    });
}

/// A snapshot as PNG (Windows Imaging Component), into a file the user named.
pub fn save_png(window: &slint::Window, path: &Path) -> Result<(), String> {
    let buffer = window.take_snapshot().map_err(|e| e.to_string())?;
    let (w, h) = (buffer.width(), buffer.height());
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for p in buffer.as_slice() {
        bgra.extend_from_slice(&[p.b, p.g, p.r, 255]);
    }
    let png = emberwick_ui::gfx::encode_png(w, h, w * 4, &bgra).map_err(|e| e.to_string())?;
    emberwick_core::files::write_user_file(path, png).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scripts() {
        let steps =
            parse("wait:800; click:10,20 ;type:Hallo Welt;key:esc;scroll:1,2,-300;snap:out/a.jpg")
                .unwrap();
        assert_eq!(steps.len(), 6);
        assert_eq!(steps[1], Step::Click(10.0, 20.0));
        assert_eq!(steps[2], Step::Type("Hallo Welt".into()));
        assert_eq!(steps[4], Step::Scroll(1.0, 2.0, -300.0));
        assert_eq!(
            parse("key:ctrl+alt+space").unwrap()[0],
            Step::Keys(vec![Key::Control.into(), Key::Alt.into(), " ".into()])
        );
        assert!(parse("key:hyper").is_err());
        assert!(parse("click:1").is_err());
        assert!(parse("fliegen:1").is_err());
    }
}
