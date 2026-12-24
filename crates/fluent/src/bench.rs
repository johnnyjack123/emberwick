//! Development runs: off-screen windows, a watchdog, and the time to the first frame.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer};

/// Off-screen windows sit here: far outside every monitor.
pub const OFFSCREEN: i32 = -20000;

/// Selects the winit backend with `renderer`. `offscreen` windows neither take the focus
/// nor a taskbar slot from the user, and open outside the screen.
pub fn select_backend(renderer: &str, offscreen: bool) {
    let mut selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(renderer.into());
    if offscreen {
        selector = selector.with_winit_window_attributes_hook(|attrs| {
            use slint::winit_030::winit;
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs
                .with_active(false)
                .with_skip_taskbar(true)
                .with_position(winit::dpi::PhysicalPosition::new(OFFSCREEN, OFFSCREEN))
        });
    }
    if let Err(e) = selector.select() {
        emberwick_core::warn!("Renderer {renderer} nicht verfügbar, Standard wird verwendet: {e}");
    }
}

/// Ends the event loop after `secs`; if that does not happen, ends the process.
pub fn quit_after(secs: f64) -> Timer {
    let secs = secs.clamp(0.5, 600.0);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(secs + 5.0));
        emberwick_core::warn!("Watchdog: Fenster hat sich nicht rechtzeitig beendet");
        std::process::exit(3);
    });
    let timer = Timer::default();
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_secs_f64(secs),
        || {
            let _ = slint::quit_event_loop();
        },
    );
    timer
}

/// When the window showed its first frame, counted from `started` (process start).
#[derive(Default)]
pub struct FirstFrame {
    first: Cell<Option<Duration>>,
    probe: RefCell<Option<Timer>>,
}

impl FirstFrame {
    /// Slint draws the first frame before it makes the window visible, and not in
    /// response to a redraw event, so visibility marks the first frame.
    pub fn watch<C: ComponentHandle + 'static>(ui: &C, started: Instant) -> Rc<FirstFrame> {
        let watch = Rc::new(FirstFrame::default());
        let probe = Timer::default();
        let (w, weak) = (Rc::downgrade(&watch), ui.as_weak());
        probe.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(1),
            move || {
                let (Some(w), Some(ui)) = (w.upgrade(), weak.upgrade()) else {
                    return;
                };
                if w.first.get().is_none()
                    && crate::win::hwnd(ui.window()).is_some_and(crate::win::is_visible)
                {
                    w.first.set(Some(started.elapsed()));
                    if let Some(t) = w.probe.borrow().as_ref() {
                        t.stop();
                    }
                }
            },
        );
        *watch.probe.borrow_mut() = Some(probe);
        watch
    }

    pub fn get(&self) -> Option<Duration> {
        self.first.get()
    }
}

/// One line of measurements for `--bench <file>`, appended to the file the developer named.
pub fn write_line(path: &std::path::Path, what: &str, first: Option<Duration>) {
    let mb = |b: u64| b as f64 / 1048576.0;
    let (private, ws) = crate::win::memory();
    let line = format!(
        "{what} first_frame_ms={:.0} private_mb={:.1} ws_mb={:.1}\n",
        first.map_or(-1.0, |d| d.as_secs_f64() * 1000.0),
        mb(private),
        mb(ws),
    );
    if let Err(e) = emberwick_core::files::append_user_file(path, line) {
        emberwick_core::warn!("Messwerte nicht geschrieben: {e}");
    }
}
