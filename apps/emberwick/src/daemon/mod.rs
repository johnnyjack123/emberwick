//! The resident process. Kept deliberately small (target: < 5 MB private bytes):
//! one thread, one hidden window, a tray icon, and nothing loaded that it does not need.
//!
//! Everything arrives as a window message: the Copilot key (shell fast path or the
//! hook fallback), IPC (`WM_COPYDATA`), the tray, hotkeys and timers. Each app that is
//! switched on has its shortcuts; a key shared by two apps opens one on a tap and the
//! other on a hold (`emberwick_core::shortcut`). The window procedure only queues
//! [`Event`]s; the loop handles them after dispatch, so the handlers may freely call APIs
//! that pump messages (menus, cross-process sends) without re-entering themselves.

mod autostart;
mod copilot;
mod held;
mod hook;
mod press;
mod tray;
mod wake;
mod workers;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
};
use windows::Win32::System::Threading::{CreateMutexW, INFINITE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::NIN_SELECT;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DefWindowProcW, DestroyWindow, DispatchMessageW, KillTimer,
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
    PostQuitMessage, QS_ALLINPUT, RegisterWindowMessageW, SetTimer, TranslateMessage, WM_APP,
    WM_CLOSE, WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_ENDSESSION, WM_HOTKEY,
    WM_QUERYENDSESSION, WM_QUIT, WM_TIMER, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::w;

use emberwick_core::app::{self, WM_COPILOT_KEY};
use emberwick_core::config::{App, Config};
use emberwick_core::hotkey::Chord;
use emberwick_core::ipc::{self, Command, Taken, WorkerMode};
use emberwick_core::shortcut::{self, Key, Targets};
use emberwick_core::{error, info, warn};

use crate::win::{self, OwnedHandle};
use crate::{Via, process};

pub struct Options {
    /// From a protocol activation that started this process.
    pub initial: Option<Command>,
    /// Debug: exit after this many seconds.
    pub run_for: Option<u32>,
    pub ignored: Vec<String>,
}

const WM_TRAY: u32 = WM_APP + 2;
/// From the wake word thread: the runtime heard the wake word.
const WM_WAKE: u32 = WM_APP + 3;
const TIMER_EXIT: usize = 1;
const TIMER_MEMORY: usize = 2;
const TIMER_HOLD_POLL: usize = 3;
const TIMER_HOTKEY_POLL: usize = 4;
/// Ends a pause the settings forgot to end (closed while recording a shortcut).
const TIMER_PAUSE: usize = 5;
const PAUSE_MS: u32 = 30_000;
const MEMORY_REPORT_MS: u32 = 10_000;
/// Key release shows up within a frame; the timer is idle outside a hold.
const HOLD_POLL_MS: u32 = 15;
/// `RegisterHotKey` ids of the combinations: this plus their index.
const FIRST_HOTKEY_ID: i32 = 1;
const MAX_HOTKEYS: i32 = 64;
/// NIN_SELECT | NINF_KEY: the icon was activated with the keyboard.
const NIN_KEYSELECT: u32 = NIN_SELECT | 0x1;

enum Event {
    Command {
        cmd: Command,
        sender: Option<HWND>,
        via: Via,
    },
    TrayMenu {
        x: i32,
        y: i32,
    },
    TaskbarCreated,
    Timer(usize),
    Hotkey(i32),
    /// A question for the assistant (from the launcher).
    Ask(String),
    Wake,
    EndSession,
}

thread_local! {
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
}

/// Registered message the shell broadcasts when Explorer (and the taskbar) restarts.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Per app (in the order of [`App::ALL`]): which of its shortcuts another program holds
/// ([`Taken`]). The window procedure answers the app's query from it without waiting for
/// the event loop.
static TAKEN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

fn app_index(app: App) -> usize {
    App::ALL.iter().position(|a| *a == app).unwrap_or(0)
}

fn push(event: Event) {
    EVENTS.with(|q| q.borrow_mut().push_back(event));
}

fn pop() -> Option<Event> {
    EVENTS.with(|q| q.borrow_mut().pop_front())
}

pub fn run(opts: Options) -> i32 {
    emberwick_core::files::init(emberwick_core::files::Role::Daemon);
    info!(
        "Start {} {} (PID {}), Paket: {}",
        app::DISPLAY_NAME,
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        process::package_full_name()
            .as_deref()
            .unwrap_or("keine Paket-Identität")
    );
    if !opts.ignored.is_empty() {
        warn!("Unbekannte Argumente ignoriert: {:?}", opts.ignored);
    }

    // SAFETY: plain call; ERROR_ALREADY_EXISTS is read right after it.
    let mutex = unsafe { CreateMutexW(None, false, app::DAEMON_MUTEX_W) };
    let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _mutex = mutex.ok().map(OwnedHandle);
    if already_running {
        return forward_to_running(opts.initial.unwrap_or(Command::ShowApp));
    }

    if let Err(e) = process::set_eco_qos(true) {
        warn!("EcoQoS nicht verfügbar: {e}");
    }
    // SAFETY: once per thread, before any COM use (the window property store is COM).
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };

    let loaded = Config::load();
    for problem in &loaded.problems {
        warn!("Einstellungen: {problem}");
    }
    emberwick_core::i18n::init(&loaded.config);

    let hwnd = match win::create_window(
        app::DAEMON_WINDOW_CLASS_W,
        app::DAEMON_WINDOW_TITLE_W,
        Some(wndproc),
        WS_EX_TOOLWINDOW,
        WS_POPUP,
        None,
    ) {
        Ok(h) => h,
        Err(e) => {
            error!("Fenster fehlgeschlagen: {e}");
            return 1;
        }
    };
    // SAFETY: constant string.
    TASKBAR_CREATED.store(
        unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        Ordering::Relaxed,
    );

    match copilot::register_fast_path(hwnd) {
        Ok(()) => info!("Copilot-Taste: Fast-Path am Fenster registriert"),
        Err(e) => warn!("Copilot-Taste: Fast-Path-Registrierung fehlgeschlagen: {e}"),
    }

    let mut daemon = Daemon {
        hwnd,
        config: loaded.config,
        tray: tray::Tray::new(hwnd, WM_TRAY),
        workers: workers::Workers::default(),
        hold_target: None,
        hold_watch: None,
        copilot: Targets::default(),
        chords: Vec::new(),
        chord_press: None,
        paused: false,
        wake: None,
        dev_run: opts.run_for.is_some(),
    };
    if !daemon.tray.add() {
        warn!("Tray-Symbol konnte nicht angelegt werden (Explorer läuft nicht?)");
    }
    daemon.apply_config();

    // SAFETY: timers on our own window.
    unsafe {
        if let Some(secs) = opts.run_for {
            info!("Beendet sich nach {secs} s (--for)");
            SetTimer(Some(hwnd), TIMER_EXIT, secs.saturating_mul(1000), None);
        }
        SetTimer(Some(hwnd), TIMER_MEMORY, MEMORY_REPORT_MS, None);
    }

    if let Some(cmd) = opts.initial {
        info!("Per Protokoll gestartet: {cmd:?}");
        push(Event::Command {
            cmd,
            sender: None,
            via: Via::Ipc,
        });
    }

    let code = daemon.run_loop();
    daemon.shutdown();
    info!("Beendet (Code {code})");
    code
}

/// Another instance owns the mutex: hand the command over and exit.
fn forward_to_running(cmd: Command) -> i32 {
    // A protocol activation may carry the right to take the foreground; pass it on.
    // SAFETY: plain call.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    // The running instance may still be creating its window.
    for _ in 0..40 {
        if let Some(hwnd) = ipc::find_daemon() {
            return match ipc::send(hwnd, None, cmd) {
                Ok(()) => {
                    info!("An laufenden Hintergrundprozess weitergegeben: {cmd:?}");
                    0
                }
                Err(e) => {
                    warn!("Weitergabe von {cmd:?} fehlgeschlagen: {e}");
                    1
                }
            };
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    warn!("Hintergrundprozess läuft, aber sein Fenster fehlt; {cmd:?} verworfen");
    1
}

struct Daemon {
    hwnd: HWND,
    config: Config,
    tray: tray::Tray,
    workers: workers::Workers,
    /// Worker started by the current Copilot hold; receives the hold stop.
    hold_target: Option<WorkerMode>,
    /// Physical key state during the current hold (see `held`).
    hold_watch: Option<held::Watch>,
    /// The apps the Copilot key opens.
    copilot: Targets,
    /// The registered combinations and the apps they open.
    chords: Vec<Bound>,
    /// A press of a combination that is still being told apart (tap or hold), or a hold
    /// of it that has not ended yet.
    chord_press: Option<ChordPress>,
    /// The settings record a shortcut: combinations are unregistered, the Copilot key
    /// opens nothing.
    paused: bool,
    /// The wake word subscription, while it is switched on.
    wake: Option<wake::Listener>,
    /// Started with `--for` (measurements, tests): leaves the autostart value alone,
    /// which belongs to the installed or registered build.
    dev_run: bool,
}

struct Bound {
    id: i32,
    chord: Chord,
    targets: Targets,
}

/// Keeps chord and targets of the press, so a config reload in the middle of a hold
/// still ends it properly.
struct ChordPress {
    press: press::Press,
    chord: Chord,
    targets: Targets,
}

impl Daemon {
    fn run_loop(&mut self) -> i32 {
        let mut msg = MSG::default();
        loop {
            // Waiting on the worker handles here replaces a reaper thread.
            let handles = self.workers.handles();
            // SAFETY: the handles stay open until reaped below.
            let wait = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            let index = wait.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if index < handles.len()
                && let Some(mode) = self.workers.reap(handles[index])
                && self.hold_target == Some(mode)
            {
                self.hold_target = None;
            }
            // SAFETY: standard message pump on the window's thread.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return msg.wParam.0 as i32;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            while let Some(event) = pop() {
                self.handle(event);
            }
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Command { cmd, sender, via } => self.on_command(cmd, sender, via),
            Event::TrayMenu { x, y } => {
                let (circle, assist) = (self.config.circle.enabled, self.config.assistant.enabled);
                let cmd = match tray::show_menu(self.hwnd, x, y, circle, assist) {
                    Some(tray::MenuChoice::Circle) => Command::OpenCircle,
                    Some(tray::MenuChoice::Assist) => Command::OpenAssist,
                    Some(tray::MenuChoice::App) => Command::ShowApp,
                    Some(tray::MenuChoice::Quit) => Command::Quit,
                    None => return,
                };
                self.on_command(cmd, None, Via::Menu);
            }
            Event::TaskbarCreated => {
                info!("Explorer neu gestartet, Tray-Symbol wird neu angelegt");
                self.tray.readd();
            }
            Event::Timer(TIMER_EXIT) => {
                info!("Zeitlimit erreicht");
                self.quit();
            }
            Event::Timer(TIMER_MEMORY) => {
                // SAFETY: own timer.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_MEMORY) };
                if let Some(mem) = process::memory() {
                    info!("Speicher im Leerlauf: {mem}");
                }
            }
            Event::Timer(TIMER_HOLD_POLL) => self.poll_hold(),
            Event::Timer(TIMER_HOTKEY_POLL) => self.poll_hotkey(),
            Event::Timer(TIMER_PAUSE) => {
                info!("Aufnahme eines Tastenkürzels nicht beendet, Tastenkürzel wieder aktiv");
                self.resume();
            }
            Event::Timer(_) => {}
            Event::Hotkey(id) => self.on_hotkey(id),
            Event::Ask(_) if !self.config.assistant.enabled => {
                info!("Frage verworfen: der Assistent ist ausgeschaltet");
            }
            Event::Ask(text) => {
                info!("Frage an den Assistenten ({} Zeichen)", text.chars().count());
                // SAFETY: plain call; the launcher had the foreground and hands it on.
                let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
                self.workers.ask(text, self.hwnd);
            }
            Event::Wake => {
                if self.config.assistant.enabled {
                    self.trigger(WorkerMode::Assist, Command::OpenAssist, Via::Wake);
                }
            }
            Event::EndSession => self.shutdown(),
        }
    }

    fn on_command(&mut self, cmd: Command, sender: Option<HWND>, via: Via) {
        info!("Befehl {cmd:?} (via {})", via.as_str());
        let copilot = matches!(
            cmd,
            Command::CopilotTap | Command::CopilotHoldStart | Command::CopilotHoldStop
        );
        // A stop still ends a hold that began before the pause or the change.
        if copilot && cmd != Command::CopilotHoldStop {
            if self.paused {
                info!("Copilot-Taste ignoriert: ein Tastenkürzel wird aufgenommen");
                return;
            }
            if self.copilot == Targets::default() {
                info!("Copilot-Taste ignoriert: keine eingeschaltete App nutzt sie");
                return;
            }
        }
        let opens = match cmd {
            Command::OpenCircle => Some(App::Circle),
            Command::OpenAssist | Command::AskAbout => Some(App::Assistant),
            Command::OpenLauncher => Some(App::Launcher),
            _ => None,
        };
        if let Some(app) = opens
            && !self.config.enabled(app)
        {
            let name = app.name().of(emberwick_core::i18n::Lang::De);
            info!("{cmd:?} ignoriert: {name} ist ausgeschaltet");
            return;
        }
        match cmd {
            Command::CopilotTap => self.tap(self.copilot, Via::Tap),
            Command::CopilotHoldStart => {
                let keys = held::Keys::now();
                info!("Halten beginnt, gedrückt: {keys}");
                self.hold_watch = Some(held::Watch::start(keys));
                // SAFETY: own window; replaces a running timer with the same id.
                unsafe { SetTimer(Some(self.hwnd), TIMER_HOLD_POLL, HOLD_POLL_MS, None) };
                self.hold(self.copilot, Via::Hold);
            }
            Command::CopilotHoldStop => {
                let keys = held::Keys::now();
                // Without a watch, the poll already ended this hold.
                if let Some(w) = self.hold_watch.as_mut() {
                    match w.on_shell_stop(keys) {
                        held::Verdict::Holding => info!(
                            "Windows meldet das Ende nach {} ms, gedrückt ist aber noch {keys}: warte aufs Loslassen",
                            w.elapsed_ms()
                        ),
                        held::Verdict::Ended(why) => self.end_hold(why),
                    }
                }
            }
            Command::OpenCircle => self.trigger(WorkerMode::Circle, cmd, via),
            Command::OpenAssist | Command::AskAbout => self.trigger(WorkerMode::Assist, cmd, via),
            Command::OpenLauncher => self.trigger(WorkerMode::Launcher, cmd, via),
            // Answered in the window procedure.
            Command::QueryShortcuts(_) => {}
            Command::PauseShortcuts => self.pause(),
            Command::ResumeShortcuts => self.resume(),
            Command::ConfigChanged => self.reload_config(),
            Command::ShowApp => workers::launch_client(),
            Command::Quit => self.quit(),
            Command::WorkerLeaving(mode) => match sender {
                Some(hwnd) => self.workers.leaving(mode, hwnd),
                None => warn!("Abmeldung ohne Absenderfenster ignoriert"),
            },
            Command::WorkerReady(mode) => match sender {
                Some(hwnd) => self.workers.on_ready(mode, hwnd, self.hwnd),
                None => warn!("Anmeldung ohne Absenderfenster ignoriert"),
            },
        }
    }

    fn poll_hold(&mut self) {
        let Some(w) = self.hold_watch.as_mut() else {
            // SAFETY: own timer.
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_HOLD_POLL) };
            return;
        };
        let (changed, verdict) = w.on_poll(held::Keys::now());
        if let Some(keys) = changed {
            info!("Copilot-Taste nach {} ms: gedrückt {keys}", w.elapsed_ms());
        }
        if let held::Verdict::Ended(why) = verdict {
            self.end_hold(why);
        }
    }

    fn end_hold(&mut self, why: &str) {
        // SAFETY: own timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_HOLD_POLL) };
        if let Some(w) = self.hold_watch.take() {
            let late = if w.shell_stopped() {
                ""
            } else {
                ", Windows hat das Ende noch nicht gemeldet"
            };
            info!("Halten endet nach {} ms ({why}{late})", w.elapsed_ms());
        }
        self.release_hold();
    }

    /// Opens `app` for a press that has no hold of its own: the assistant like a tap of
    /// the Copilot key (a second one closes it), the others with their open command.
    fn open(&mut self, app: App, via: Via) {
        match app {
            App::Assistant => self.trigger(WorkerMode::Assist, Command::CopilotTap, via),
            App::Circle => self.trigger(WorkerMode::Circle, Command::OpenCircle, via),
            App::Launcher => self.trigger(WorkerMode::Launcher, Command::OpenLauncher, via),
        }
    }

    fn tap(&mut self, targets: Targets, via: Via) {
        if let Some(app) = targets.on_tap() {
            self.open(app, via);
        }
    }

    /// The assistant listens until the key is released and gets the stop; the other apps
    /// just open.
    fn hold(&mut self, targets: Targets, via: Via) {
        self.hold_target = None;
        match targets.on_hold() {
            Some(App::Assistant) => {
                self.hold_target = Some(WorkerMode::Assist);
                self.trigger(WorkerMode::Assist, Command::CopilotHoldStart, Via::Hold);
            }
            Some(app) => self.open(app, via),
            None => {}
        }
    }

    fn release_hold(&mut self) {
        match self.hold_target.take() {
            Some(mode) => self
                .workers
                .forward(mode, Command::CopilotHoldStop, self.hwnd),
            None => info!("Halten beendet, aber kein Worker wartet darauf"),
        }
    }

    fn on_hotkey(&mut self, id: i32) {
        if self.paused {
            return;
        }
        let Some((chord, targets)) = self
            .chords
            .iter()
            .find(|b| b.id == id)
            .map(|b| (b.chord, b.targets))
        else {
            return;
        };
        // Screen search and quick search do the same for tap and hold: no need to wait.
        if let Some(app) = targets.single()
            && app != App::Assistant
        {
            self.open(app, Via::Hotkey);
            return;
        }
        if self.chord_press.is_some() {
            return;
        }
        self.chord_press = Some(ChordPress {
            press: press::Press::start(),
            chord,
            targets,
        });
        // SAFETY: own window; replaces a running timer with the same id.
        unsafe { SetTimer(Some(self.hwnd), TIMER_HOTKEY_POLL, HOLD_POLL_MS, None) };
    }

    fn poll_hotkey(&mut self) {
        let Some(p) = self.chord_press.as_mut() else {
            // SAFETY: own timer.
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_HOTKEY_POLL) };
            return;
        };
        let (chord, targets) = (p.chord, p.targets);
        let step = p.press.on_poll(press::key_down(chord.vk));
        let elapsed = p.press.elapsed_ms();
        match step {
            press::Step::Wait => {}
            press::Step::Tap => {
                self.stop_hotkey_poll();
                info!("Tastenkürzel {chord} getippt ({elapsed} ms)");
                self.tap(targets, Via::Hotkey);
            }
            press::Step::HoldStart => {
                info!("Tastenkürzel {chord} gehalten: Halten beginnt");
                self.hold(targets, Via::Hotkey);
            }
            press::Step::HoldEnd(why) => {
                self.stop_hotkey_poll();
                info!("Halten des Tastenkürzels endet nach {elapsed} ms ({why})");
                self.release_hold();
            }
        }
    }

    fn stop_hotkey_poll(&mut self) {
        self.chord_press = None;
        // SAFETY: own timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_HOTKEY_POLL) };
    }

    fn trigger(&mut self, mode: WorkerMode, cmd: Command, via: Via) {
        // We were just handed user input (key, menu, hotkey); let the worker take
        // the foreground with its overlay or pill.
        // SAFETY: plain call.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        self.workers.trigger(mode, cmd, via, self.hwnd);
    }

    fn reload_config(&mut self) {
        let loaded = Config::load();
        for problem in &loaded.problems {
            warn!("Einstellungen: {problem}");
        }
        // The tray menu is built on every open and picks this up.
        emberwick_core::i18n::init(&loaded.config);
        self.config = loaded.config;
        self.apply_config();
        self.workers.forward_all(Command::ConfigChanged, self.hwnd);
        info!("Einstellungen neu geladen");
    }

    /// Brings hook, shortcuts, wake word and autostart in line with the config.
    fn apply_config(&mut self) {
        let keys = shortcut::keymap(&self.config);
        self.copilot = keys
            .iter()
            .find(|(k, _)| *k == Key::Copilot)
            .map(|(_, t)| *t)
            .unwrap_or_default();
        let want_hook = self.copilot != Targets::default() && self.config.hotkeys.hook_fallback;
        if want_hook && !hook::installed() {
            match hook::install(self.hwnd) {
                Ok(()) => info!("Tastatur-Hook für die Copilot-Taste aktiv"),
                Err(e) => warn!("Tastatur-Hook fehlgeschlagen: {e}"),
            }
        } else if !want_hook && hook::installed() {
            hook::uninstall();
            info!("Tastatur-Hook entfernt");
        }

        self.unregister_chords();
        if !self.paused {
            self.register_chords();
        }
        if !self.dev_run {
            autostart::sync(self.config.general.autostart);
        }

        // Off means nothing listens for the assistant, the microphone included.
        let mut wake = self.config.wakeword.clone();
        wake.enabled &= self.config.assistant.enabled;
        let same = self.wake.as_ref().is_some_and(|w| w.matches(&wake));
        if !same {
            self.wake = None;
            self.wake = wake::Listener::start(&wake, self.hwnd, WM_WAKE);
        }
    }

    /// Registers every combination of the apps that are switched on, once per combination,
    /// and notes which of their entries another program holds.
    fn register_chords(&mut self) {
        let mut taken: Vec<Chord> = Vec::new();
        for (key, targets) in shortcut::keymap(&self.config) {
            let Key::Chord(chord) = key else {
                continue;
            };
            let id = FIRST_HOTKEY_ID + self.chords.len() as i32 + taken.len() as i32;
            if id >= FIRST_HOTKEY_ID + MAX_HOTKEYS {
                warn!("Zu viele Tastenkürzel, {chord} wird nicht registriert");
                continue;
            }
            // MOD_NOREPEAT stops auto-repeat from re-triggering.
            let mods = HOT_KEY_MODIFIERS(chord.modifiers) | MOD_NOREPEAT;
            // SAFETY: own window.
            match unsafe { RegisterHotKey(Some(self.hwnd), id, mods, chord.vk) } {
                Ok(()) => {
                    info!("Tastenkürzel {chord} aktiv ({targets:?})");
                    self.chords.push(Bound { id, chord, targets });
                }
                Err(e) => {
                    warn!("Tastenkürzel {chord} ist bereits belegt: {e}");
                    taken.push(chord);
                }
            }
        }
        for app in App::ALL {
            let mut mask = 0u32;
            if self.config.enabled(app) {
                for (i, s) in self.config.shortcuts(app).iter().enumerate().take(32) {
                    if matches!(Key::of(s), Some(Key::Chord(c)) if taken.contains(&c)) {
                        mask |= 1 << i;
                    }
                }
            }
            TAKEN[app_index(app)].store(mask, Ordering::Relaxed);
        }
    }

    /// Keeps what [`TAKEN`] says: a pause does not free a combination of another program.
    fn unregister_chords(&mut self) {
        for b in self.chords.drain(..) {
            // SAFETY: registered on this window above.
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), b.id) };
        }
    }

    fn pause(&mut self) {
        if !self.paused {
            info!("Tastenkürzel pausiert: die Einstellungen nehmen eines auf");
        }
        self.paused = true;
        self.unregister_chords();
        // SAFETY: own window; a second pause restarts the timer.
        unsafe { SetTimer(Some(self.hwnd), TIMER_PAUSE, PAUSE_MS, None) };
    }

    fn resume(&mut self) {
        // SAFETY: own timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_PAUSE) };
        if !std::mem::replace(&mut self.paused, false) {
            return;
        }
        info!("Tastenkürzel wieder aktiv");
        self.unregister_chords();
        self.register_chords();
    }

    fn quit(&mut self) {
        self.shutdown();
        // SAFETY: own window; WM_DESTROY posts WM_QUIT.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    /// Idempotent cleanup of everything visible or system-wide.
    fn shutdown(&mut self) {
        self.tray.remove();
        if hook::installed() {
            hook::uninstall();
        }
        self.unregister_chords();
        self.wake = None;
    }
}

/// Why Windows ends the session, from the `lParam` of `WM_QUERYENDSESSION` and
/// `WM_ENDSESSION`. `ENDSESSION_CLOSEAPP`: an installer or update frees files through
/// the Restart Manager, which ends the process if it does not exit.
fn end_reason(lparam: LPARAM) -> String {
    const CLOSEAPP: isize = 0x1;
    const CRITICAL: isize = 0x4000_0000;
    const LOGOFF: isize = 0x8000_0000;
    let mut parts = Vec::new();
    if lparam.0 & CLOSEAPP != 0 {
        parts.push("Programm soll schließen (Restart Manager)");
    }
    if lparam.0 & CRITICAL != 0 {
        parts.push("erzwungen");
    }
    if lparam.0 & LOGOFF != 0 {
        parts.push("Abmelden");
    }
    if parts.is_empty() {
        parts.push("Herunterfahren oder Neustart");
    }
    format!("{}, lParam {:#x}", parts.join(", "), lparam.0)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COPILOT_KEY => {
            if let Some(cmd) = Command::from_copilot_wparam(wparam.0) {
                let via = if cmd == Command::CopilotTap {
                    Via::Tap
                } else {
                    Via::Hold
                };
                push(Event::Command {
                    cmd,
                    sender: None,
                    via,
                });
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            // SAFETY: lparam belongs to the WM_COPYDATA being handled.
            let sender = (wparam.0 != 0).then_some(HWND(wparam.0 as *mut _));
            match unsafe { ipc::decode_copydata(lparam) } {
                Some(Command::QueryShortcuts(app)) => {
                    let taken = Taken(TAKEN[app_index(app)].load(Ordering::Relaxed));
                    LRESULT(taken.to_result() as isize)
                }
                Some(cmd) => {
                    push(Event::Command {
                        cmd,
                        sender,
                        via: Via::Ipc,
                    });
                    LRESULT(1)
                }
                // SAFETY: as above.
                None => match unsafe { ipc::decode_ask(lparam) } {
                    Some(text) => {
                        push(Event::Ask(text));
                        LRESULT(1)
                    }
                    None => LRESULT(0),
                },
            }
        }
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the event is in LOWORD(lParam), the anchor point in wParam.
            let event = win::loword(lparam.0 as usize);
            if event == WM_CONTEXTMENU || event == NIN_SELECT || event == NIN_KEYSELECT {
                let (x, y) = win::point_from(wparam.0);
                push(Event::TrayMenu { x, y });
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            if (FIRST_HOTKEY_ID..FIRST_HOTKEY_ID + MAX_HOTKEYS).contains(&id) {
                push(Event::Hotkey(id));
            }
            LRESULT(0)
        }
        WM_WAKE => {
            push(Event::Wake);
            LRESULT(0)
        }
        WM_TIMER => {
            // The hook's timers must fire on time; they bypass the event queue.
            if !hook::on_timer(wparam.0) {
                push(Event::Timer(wparam.0));
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => {
            info!("Windows fragt, ob die Sitzung enden darf ({})", end_reason(lparam));
            LRESULT(1)
        }
        // Logged here, not in the event loop: Windows may end the process as soon as
        // this returns.
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                info!("Windows beendet die Sitzung ({}), räume auf", end_reason(lparam));
                push(Event::EndSession);
            } else {
                info!("Ende der Sitzung abgebrochen");
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            info!("WM_CLOSE erhalten (etwa taskkill ohne /F), beende");
            push(Event::Command {
                cmd: Command::Quit,
                sender: None,
                via: Via::Ipc,
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: plain call.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            push(Event::TaskbarCreated);
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_end_reasons_are_named() {
        assert_eq!(
            end_reason(LPARAM(0)),
            "Herunterfahren oder Neustart, lParam 0x0"
        );
        assert!(end_reason(LPARAM(0x1)).starts_with("Programm soll schließen (Restart Manager)"));
        let logoff = end_reason(LPARAM(0x8000_0000 | 0x4000_0000));
        assert!(logoff.starts_with("erzwungen, Abmelden"), "{logoff}");
    }
}
