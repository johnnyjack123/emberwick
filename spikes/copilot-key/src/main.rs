//! Spike: can the Copilot key be intercepted, and can a tap be told apart from a hold?
//!
//! The Copilot key is not a key of its own: the keyboard firmware sends the chord
//! LWin + LShift + F23. This spike installs a low-level keyboard hook and either
//! logs the raw events (`log`, default) or swallows the chord and classifies
//! tap vs. hold (`swallow`).
//!
//! Usage:
//!   copilot-key.exe [log]                    print every key event with timing
//!   copilot-key.exe swallow [--hold-ms 400]  swallow the chord, report TAP / HOLD
//!   --for <seconds>                          exit automatically after that time

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG, SetTimer, SetWindowsHookExW,
    TranslateMessage, WH_KEYBOARD_LL, WM_TIMER,
};

const VK_LWIN: u32 = 0x5B;
const VK_LSHIFT: u32 = 0xA0;
const VK_F23: u32 = 0x86;

/// Marks events we inject ourselves, so the hook lets them through instead of
/// buffering them again (which would loop forever).
const REPLAY_MAGIC: usize = 0xC0_91_10_7;

/// How long a lone LWin is held back while we wait to see whether LShift + F23
/// follow. The firmware sends the chord within a few ms; 150 ms is generous
/// without making normal Win shortcuts feel laggy.
const PENDING_TIMEOUT_MS: u32 = 150;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Log,
    Swallow,
}

#[derive(Clone, Copy)]
struct KeyEvent {
    vk: u32,
    scan: u32,
    up: bool,
    extended: bool,
    time: u32,
}

enum State {
    Idle,
    /// LWin (and maybe LShift) arrived; held back until we know whether F23 follows.
    Pending { buffered: Vec<KeyEvent> },
    /// F23 is down: the Copilot key is physically held (if the firmware sends the
    /// release only on key-up, which is what this spike finds out).
    CopilotDown { down_time: u32, hold_fired: bool, repeats: u32 },
    /// F23 is up; swallow the trailing LShift/LWin key-ups of the chord.
    Releasing { lwin_up: bool, lshift_up: bool },
}

struct Hook {
    mode: Mode,
    hold_ms: u32,
    state: State,
    pending_timer: usize,
    hold_timer: usize,
    last_time: Option<u32>,
}

thread_local! {
    // The LL hook and the timers run on the thread that installed the hook,
    // so thread-local state needs no locking.
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Printing from inside the hook would slow it down; Windows silently removes
/// LL hooks that exceed LowLevelHooksTimeout, so output goes through a channel.
static LOG: OnceLock<Sender<String>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

fn log(msg: String) {
    if let Some(tx) = LOG.get() {
        let _ = tx.send(msg);
    }
}

fn elapsed_ms() -> u128 {
    START.get().map(|s| s.elapsed().as_millis()).unwrap_or(0)
}

fn vk_name(vk: u32) -> String {
    match vk {
        VK_LWIN => "LWIN".into(),
        0x5C => "RWIN".into(),
        VK_LSHIFT => "LSHIFT".into(),
        0xA1 => "RSHIFT".into(),
        0xA2 => "LCTRL".into(),
        0xA3 => "RCTRL".into(),
        0xA4 => "LALT".into(),
        0xA5 => "RALT".into(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk).map(String::from).unwrap_or_default(),
        _ => format!("0x{vk:02X}"),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut mode = Mode::Log;
    let mut hold_ms = 400;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "log" => mode = Mode::Log,
            "swallow" => mode = Mode::Swallow,
            "--hold-ms" => {
                hold_ms = args.next().and_then(|v| v.parse().ok()).unwrap_or(hold_ms);
            }
            "--for" => {
                // Auto-exit, so the spike can run from a non-interactive shell.
                let secs: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(20);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(secs));
                    println!("\n({secs} s vorbei, beendet)");
                    std::process::exit(0);
                });
            }
            other => {
                eprintln!("Unbekanntes Argument: {other}");
                eprintln!("Aufruf: copilot-key [log | swallow] [--hold-ms 400] [--for <Sekunden>]");
                std::process::exit(2);
            }
        }
    }

    START.set(Instant::now()).ok();
    let (tx, rx) = mpsc::channel::<String>();
    LOG.set(tx).ok();
    std::thread::spawn(move || {
        for line in rx {
            println!("{line}");
        }
    });

    HOOK.with(|h| {
        *h.borrow_mut() = Some(Hook {
            mode,
            hold_ms,
            state: State::Idle,
            pending_timer: 0,
            hold_timer: 0,
            last_time: None,
        })
    });

    match mode {
        Mode::Log => println!(
            "Modus: log. Alle Tastenereignisse werden angezeigt, nichts wird abgefangen.\n\
             Drücke die Copilot-Taste einmal kurz und einmal lange (~1 s). Beenden mit Strg+C.\n"
        ),
        Mode::Swallow => println!(
            "Modus: swallow (Halten ab {hold_ms} ms). Die Copilot-Taste wird abgefangen,\n\
             Copilot sollte sich nicht mehr öffnen. Andere Win-Kürzel müssen weiter funktionieren.\n\
             Beenden mit Strg+C.\n"
        ),
    }

    unsafe {
        let module = GetModuleHandleW(None).expect("GetModuleHandleW");
        let _hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(module.into()), 0)
            .expect("SetWindowsHookExW");

        // LL hooks are only called while this thread pumps messages.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                on_timer(msg.wParam.0);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let ev = KeyEvent {
            vk: info.vkCode,
            scan: info.scanCode,
            up: info.flags.contains(LLKHF_UP),
            extended: info.flags.contains(LLKHF_EXTENDED),
            time: info.time,
        };
        let injected = info.flags.contains(LLKHF_INJECTED);
        let ours = info.dwExtraInfo == REPLAY_MAGIC;

        let swallow = HOOK.with(|h| {
            let mut guard = h.borrow_mut();
            let hook = guard.as_mut().expect("hook state");
            hook.log_raw(&ev, injected, ours);
            if hook.mode == Mode::Swallow && !ours {
                hook.handle(ev)
            } else {
                false
            }
        });
        if swallow {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn on_timer(id: usize) {
    HOOK.with(|h| {
        let mut guard = h.borrow_mut();
        let Some(hook) = guard.as_mut() else { return };
        if id == hook.pending_timer {
            hook.kill_pending_timer();
            if let State::Pending { buffered } = std::mem::replace(&mut hook.state, State::Idle) {
                log(format!("           … kein F23 nach {PENDING_TIMEOUT_MS} ms, Tasten werden weitergegeben"));
                replay(&buffered);
            }
        } else if id == hook.hold_timer {
            hook.kill_hold_timer();
            if let State::CopilotDown { hold_fired, .. } = &mut hook.state {
                *hold_fired = true;
                log(format!(
                    "  >>> HOLD erkannt nach {} ms  →  würde die Bildschirmsuche öffnen",
                    hook.hold_ms
                ));
            }
        }
    });
}

impl Hook {
    fn log_raw(&mut self, ev: &KeyEvent, injected: bool, ours: bool) {
        let delta = self
            .last_time
            .map(|t| format!("+{:>5} ms", ev.time.wrapping_sub(t)))
            .unwrap_or_else(|| "         ".into());
        self.last_time = Some(ev.time);
        let mut flags = Vec::new();
        if ev.extended {
            flags.push("ext");
        }
        if injected {
            flags.push(if ours { "replay" } else { "injected" });
        }
        log(format!(
            "{:>7} ms {delta}  {:<4} {:<7} scan=0x{:02X} {}",
            elapsed_ms(),
            if ev.up { "UP" } else { "DOWN" },
            vk_name(ev.vk),
            ev.scan,
            flags.join(",")
        ));
    }

    /// Returns true if the event must be swallowed.
    fn handle(&mut self, ev: KeyEvent) -> bool {
        match &mut self.state {
            State::Idle => {
                if ev.vk == VK_LWIN && !ev.up {
                    self.state = State::Pending { buffered: vec![ev] };
                    self.start_pending_timer();
                    true
                } else {
                    false
                }
            }
            State::Pending { buffered } => {
                let only_lwin = buffered.len() == 1;
                if ev.vk == VK_LSHIFT && !ev.up && only_lwin {
                    buffered.push(ev);
                    true
                } else if ev.vk == VK_F23 && !ev.up && buffered.len() == 2 {
                    // The full chord arrived: it is the Copilot key. Windows never
                    // saw LWin/LShift go down, so it must not see them go up either.
                    self.kill_pending_timer();
                    self.state = State::CopilotDown { down_time: ev.time, hold_fired: false, repeats: 0 };
                    self.start_hold_timer();
                    log("  >>> Copilot-Taste gedrückt".into());
                    true
                } else if ev.vk == VK_LWIN && !ev.up {
                    // Auto-repeat of a held Win key: keep waiting.
                    true
                } else {
                    // Something else: it was a normal Win shortcut. Replay what we
                    // held back *together with* the current event, because events
                    // we inject are queued behind the one being processed right now.
                    let mut events = std::mem::take(buffered);
                    events.push(ev);
                    self.kill_pending_timer();
                    self.state = State::Idle;
                    replay(&events);
                    true
                }
            }
            State::CopilotDown { down_time, hold_fired, repeats } => {
                if ev.vk == VK_F23 && !ev.up {
                    *repeats += 1;
                    true
                } else if ev.vk == VK_F23 && ev.up {
                    let held = ev.time.wrapping_sub(*down_time);
                    let (fired, reps) = (*hold_fired, *repeats);
                    self.kill_hold_timer();
                    if fired {
                        log(format!("  >>> losgelassen nach {held} ms ({reps} Auto-Repeats)"));
                    } else {
                        log(format!(
                            "  >>> TAP ({held} ms, {reps} Auto-Repeats)  →  würde den Assistenten öffnen"
                        ));
                    }
                    self.state = State::Releasing { lwin_up: false, lshift_up: false };
                    true
                } else if (ev.vk == VK_LWIN || ev.vk == VK_LSHIFT) && !ev.up {
                    // Auto-repeat of the chord's modifiers while held.
                    true
                } else {
                    // A modifier going up before F23 means the firmware releases in a
                    // different order; swallow it as part of the chord.
                    ev.vk == VK_LWIN || ev.vk == VK_LSHIFT
                }
            }
            State::Releasing { lwin_up, lshift_up } => {
                let swallow = match (ev.vk, ev.up) {
                    (VK_LWIN, true) => {
                        *lwin_up = true;
                        true
                    }
                    (VK_LSHIFT, true) => {
                        *lshift_up = true;
                        true
                    }
                    _ => false,
                };
                if (*lwin_up && *lshift_up) || !swallow {
                    self.state = State::Idle;
                    if !swallow {
                        // The chord ended without its modifier key-ups; handle the
                        // new event from a clean state.
                        return self.handle(ev);
                    }
                }
                swallow
            }
        }
    }

    fn start_pending_timer(&mut self) {
        self.pending_timer = unsafe { SetTimer(None, 0, PENDING_TIMEOUT_MS, None) };
    }

    fn kill_pending_timer(&mut self) {
        if self.pending_timer != 0 {
            unsafe {
                let _ = KillTimer(None, self.pending_timer);
            }
            self.pending_timer = 0;
        }
    }

    fn start_hold_timer(&mut self) {
        self.hold_timer = unsafe { SetTimer(None, 0, self.hold_ms, None) };
    }

    fn kill_hold_timer(&mut self) {
        if self.hold_timer != 0 {
            unsafe {
                let _ = KillTimer(None, self.hold_timer);
            }
            self.hold_timer = 0;
        }
    }
}

fn replay(events: &[KeyEvent]) {
    let inputs: Vec<INPUT> = events
        .iter()
        .map(|ev| {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if ev.up {
                flags |= KEYEVENTF_KEYUP;
            }
            if ev.extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(ev.vk as u16),
                        wScan: ev.scan as u16,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: REPLAY_MAGIC,
                    },
                },
            }
        })
        .collect();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}
