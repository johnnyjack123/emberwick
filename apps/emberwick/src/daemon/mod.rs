//! The resident process. Kept deliberately small (target: < 5 MB private bytes):
//! one thread, one hidden window, a tray icon, and nothing loaded that it does not need.
//!
//! Everything arrives as a window message: the Copilot key (shell fast path or the
//! hook fallback), IPC (`WM_COPYDATA`), the tray, hotkeys and timers. The extra
//! hotkey can stand in for the Copilot key: tap and hold map to the same actions; the
//! launcher hotkey toggles the search window. The window
//! procedure only queues [`Event`]s; the loop handles them after dispatch, so the
//! handlers may freely call APIs that pump messages (menus, cross-process sends)
//! without re-entering themselves.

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
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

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
use emberwick_core::config::{Config, HotkeyAction, KeyAction};
use emberwick_core::hotkey::Chord;
use emberwick_core::ipc::{self, Command, HotkeyState, WorkerMode};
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
const MEMORY_REPORT_MS: u32 = 10_000;
/// Key release shows up within a frame; the timer is idle outside a hold.
const HOLD_POLL_MS: u32 = 15;
const HOTKEY_ID: i32 = 1;
const LAUNCHER_HOTKEY_ID: i32 = 2;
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
    Hotkey,
    LauncherHotkey,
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

/// How the launcher hotkey is registered ([`HotkeyState::to_result`]); the window
/// procedure answers the app's query from it without waiting for the event loop.
static LAUNCHER_HOTKEY: AtomicUsize = AtomicUsize::new(3);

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
        hotkey: None,
        hotkey_press: None,
        launcher_hotkey: None,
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
    /// The registered extra hotkey and its action.
    hotkey: Option<(Chord, HotkeyAction)>,
    /// A press of the extra hotkey that is still being told apart (tap or hold),
    /// or a hold of it that has not ended yet.
    hotkey_press: Option<HotkeyPress>,
    /// The registered launcher hotkey.
    launcher_hotkey: Option<Chord>,
    /// The wake word subscription, while it is switched on.
    wake: Option<wake::Listener>,
    /// Started with `--for` (measurements, tests): leaves the autostart value alone,
    /// which belongs to the installed or registered build.
    dev_run: bool,
}

/// Keeps chord and action of the press, so a config reload in the middle of a
/// hold still ends it properly.
struct HotkeyPress {
    press: press::Press,
    chord: Chord,
    action: HotkeyAction,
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
                let cmd = match tray::show_menu(self.hwnd, x, y) {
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
            Event::Timer(_) => {}
            Event::Hotkey => self.on_hotkey(),
            Event::LauncherHotkey => {
                if self.launcher_hotkey.is_some() {
                    self.trigger(WorkerMode::Launcher, Command::OpenLauncher, Via::Hotkey);
                }
            }
            Event::Ask(text) => {
                info!("Frage an den Assistenten ({} Zeichen)", text.chars().count());
                // SAFETY: plain call; the launcher had the foreground and hands it on.
                let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
                self.workers.ask(text, self.hwnd);
            }
            Event::Wake => self.trigger(WorkerMode::Assist, Command::OpenAssist, Via::Wake),
            Event::EndSession => self.shutdown(),
        }
    }

    fn on_command(&mut self, cmd: Command, sender: Option<HWND>, via: Via) {
        info!("Befehl {cmd:?} (via {})", via.as_str());
        let copilot = matches!(
            cmd,
            Command::CopilotTap | Command::CopilotHoldStart | Command::CopilotHoldStop
        );
        if copilot && !self.config.hotkeys.copilot_key {
            info!("Copilot-Taste ist in den Einstellungen ausgeschaltet");
            return;
        }
        match cmd {
            Command::CopilotTap => self.key_tap(),
            Command::CopilotHoldStart => {
                let keys = held::Keys::now();
                info!("Halten beginnt, gedrückt: {keys}");
                self.hold_watch = Some(held::Watch::start(keys));
                // SAFETY: own window; replaces a running timer with the same id.
                unsafe { SetTimer(Some(self.hwnd), TIMER_HOLD_POLL, HOLD_POLL_MS, None) };
                self.start_hold(self.config.hotkeys.hold_action);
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
            Command::QueryLauncherHotkey => {}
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

    /// A tap of the Copilot key, or of the extra hotkey acting like it.
    fn key_tap(&mut self) {
        if let Some(mode) = mode_for(self.config.hotkeys.tap_action) {
            self.trigger(mode, Command::CopilotTap, Via::Tap);
        }
    }

    /// Starts the hold action; the worker gets the stop on release.
    fn start_hold(&mut self, action: KeyAction) {
        self.hold_target = mode_for(action);
        if let Some(mode) = self.hold_target {
            self.trigger(mode, Command::CopilotHoldStart, Via::Hold);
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

    fn on_hotkey(&mut self) {
        let Some((chord, action)) = self.hotkey else {
            return;
        };
        match action {
            HotkeyAction::None => {}
            // The screen search does the same for tap and hold, so it need not wait.
            HotkeyAction::Circle => {
                self.trigger(WorkerMode::Circle, Command::OpenCircle, Via::Hotkey)
            }
            HotkeyAction::Assistant | HotkeyAction::LikeCopilot => {
                if self.hotkey_press.is_some() {
                    return;
                }
                self.hotkey_press = Some(HotkeyPress {
                    press: press::Press::start(),
                    chord,
                    action,
                });
                // SAFETY: own window; replaces a running timer with the same id.
                unsafe { SetTimer(Some(self.hwnd), TIMER_HOTKEY_POLL, HOLD_POLL_MS, None) };
            }
        }
    }

    fn poll_hotkey(&mut self) {
        let Some(p) = self.hotkey_press.as_mut() else {
            // SAFETY: own timer.
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_HOTKEY_POLL) };
            return;
        };
        let (chord, action) = (p.chord, p.action);
        let step = p.press.on_poll(press::key_down(chord.vk));
        let elapsed = p.press.elapsed_ms();
        match step {
            press::Step::Wait => {}
            press::Step::Tap => {
                self.stop_hotkey_poll();
                info!("Tastenkürzel {chord} getippt ({elapsed} ms)");
                match action {
                    HotkeyAction::LikeCopilot => self.key_tap(),
                    HotkeyAction::Assistant => {
                        self.trigger(WorkerMode::Assist, Command::OpenAssist, Via::Hotkey)
                    }
                    HotkeyAction::Circle | HotkeyAction::None => {}
                }
            }
            press::Step::HoldStart => {
                info!("Tastenkürzel {chord} gehalten: Halten beginnt");
                let hold = match action {
                    HotkeyAction::LikeCopilot => self.config.hotkeys.hold_action,
                    HotkeyAction::Assistant => KeyAction::Assistant,
                    HotkeyAction::Circle | HotkeyAction::None => KeyAction::None,
                };
                self.start_hold(hold);
            }
            press::Step::HoldEnd(why) => {
                self.stop_hotkey_poll();
                info!("Halten des Tastenkürzels endet nach {elapsed} ms ({why})");
                self.release_hold();
            }
        }
    }

    fn stop_hotkey_poll(&mut self) {
        self.hotkey_press = None;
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

    /// Brings hook, hotkey and autostart in line with the config.
    fn apply_config(&mut self) {
        let keys = self.config.hotkeys.clone();
        let want_hook = keys.copilot_key && keys.hook_fallback;
        if want_hook && !hook::installed() {
            match hook::install(self.hwnd) {
                Ok(()) => info!("Tastatur-Hook für die Copilot-Taste aktiv"),
                Err(e) => warn!("Tastatur-Hook fehlgeschlagen: {e}"),
            }
        } else if !want_hook && hook::installed() {
            hook::uninstall();
            info!("Tastatur-Hook entfernt");
        }

        self.unregister_hotkey();
        let text = keys.extra_hotkey.trim();
        if !text.is_empty() && keys.extra_hotkey_action != HotkeyAction::None {
            match Chord::parse(text) {
                Ok(chord) => {
                    // SAFETY: own window; MOD_NOREPEAT stops auto-repeat from re-triggering.
                    let mods = HOT_KEY_MODIFIERS(chord.modifiers) | MOD_NOREPEAT;
                    match unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_ID, mods, chord.vk) } {
                        Ok(()) => {
                            info!("Tastenkürzel {chord} aktiv");
                            self.hotkey = Some((chord, keys.extra_hotkey_action));
                        }
                        Err(e) => warn!("Tastenkürzel {chord} ist bereits belegt: {e}"),
                    }
                }
                Err(e) => warn!("Tastenkürzel ungültig: {e}"),
            }
        }

        self.register_launcher_hotkey();
        if !self.dev_run {
            autostart::sync(self.config.general.autostart);
        }

        let same = self
            .wake
            .as_ref()
            .is_some_and(|w| w.matches(&self.config.wakeword));
        if !same {
            self.wake = None;
            self.wake = wake::Listener::start(&self.config.wakeword, self.hwnd, WM_WAKE);
        }
    }

    /// After the extra hotkey, which keeps its combination if both are the same.
    fn register_launcher_hotkey(&mut self) {
        let l = &self.config.launcher;
        let state = if !l.enabled || l.hotkey.trim().is_empty() {
            HotkeyState::Off
        } else {
            match Chord::parse(l.hotkey.trim()) {
                Ok(chord) => {
                    let mods = HOT_KEY_MODIFIERS(chord.modifiers) | MOD_NOREPEAT;
                    // SAFETY: own window.
                    match unsafe { RegisterHotKey(Some(self.hwnd), LAUNCHER_HOTKEY_ID, mods, chord.vk) } {
                        Ok(()) => {
                            info!("Launcher auf {chord} aktiv");
                            self.launcher_hotkey = Some(chord);
                            HotkeyState::Registered
                        }
                        Err(e) => {
                            warn!("Launcher-Tastenkürzel {chord} ist bereits belegt: {e}");
                            HotkeyState::Taken
                        }
                    }
                }
                Err(e) => {
                    warn!("Launcher-Tastenkürzel ungültig: {e}");
                    HotkeyState::Off
                }
            }
        };
        LAUNCHER_HOTKEY.store(state.to_result(), Ordering::Relaxed);
    }

    fn unregister_hotkey(&mut self) {
        if self.hotkey.take().is_some() {
            // SAFETY: registered on this window above.
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), HOTKEY_ID) };
        }
        if self.launcher_hotkey.take().is_some() {
            // SAFETY: registered on this window above.
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), LAUNCHER_HOTKEY_ID) };
        }
        LAUNCHER_HOTKEY.store(HotkeyState::Off.to_result(), Ordering::Relaxed);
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
        self.unregister_hotkey();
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

fn mode_for(action: KeyAction) -> Option<WorkerMode> {
    match action {
        KeyAction::Assistant => Some(WorkerMode::Assist),
        KeyAction::Circle => Some(WorkerMode::Circle),
        KeyAction::None => None,
    }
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
                Some(Command::QueryLauncherHotkey) => LRESULT(LAUNCHER_HOTKEY.load(Ordering::Relaxed) as isize),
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
            match wparam.0 as i32 {
                HOTKEY_ID => push(Event::Hotkey),
                LAUNCHER_HOTKEY_ID => push(Event::LauncherHotkey),
                _ => {}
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
