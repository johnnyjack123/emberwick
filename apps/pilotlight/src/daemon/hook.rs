//! Fallback for the Copilot key: a low-level keyboard hook (from `spikes/copilot-key`).
//!
//! The key is not a key of its own; the firmware sends the chord LWin + LShift + F23.
//! The hook holds back a lone LWin briefly, swallows the full chord, and reports
//! tap / hold start / hold stop by posting the same message the shell's fast path
//! uses, so the daemon handles both paths identically. Anything else is replayed.
//!
//! Only installed when the user enables it: a global hook sees every keystroke, and
//! the official provider path needs none of this. Keystrokes are never logged.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, KillTimer, LLKHF_EXTENDED, LLKHF_UP,
    PostMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
};

use pilotlight_core::app::{COPILOT_HOLD_START, COPILOT_HOLD_STOP, COPILOT_TAP, WM_COPILOT_KEY};

use crate::win;

const VK_LWIN: u32 = 0x5B;
const VK_LSHIFT: u32 = 0xA0;
const VK_F23: u32 = 0x86;

/// Marks events we inject ourselves, so the hook lets them through.
const REPLAY_MAGIC: usize = 0x0C09_1107;

/// How long a lone LWin is held back while waiting for LShift + F23. The firmware
/// sends the chord within a few ms; 150 ms keeps normal Win shortcuts snappy.
const PENDING_TIMEOUT_MS: u32 = 150;

/// Press duration from which a press counts as "hold".
pub const HOLD_MS: u32 = 400;

const TIMER_PENDING: usize = 0x101;
const TIMER_HOLD: usize = 0x102;

#[derive(Clone, Copy)]
struct KeyEvent {
    vk: u32,
    scan: u32,
    up: bool,
    extended: bool,
}

enum Phase {
    Idle,
    /// LWin (and maybe LShift) arrived; held back until we know whether F23 follows.
    Pending {
        buffered: Vec<KeyEvent>,
    },
    /// F23 is down: the Copilot key is physically held.
    CopilotDown {
        hold_fired: bool,
    },
    /// F23 is up; swallow the trailing LShift/LWin key-ups of the chord.
    Releasing {
        lwin_up: bool,
        lshift_up: bool,
    },
}

struct State {
    hwnd: HWND,
    hook: HHOOK,
    phase: Phase,
}

thread_local! {
    // The hook procedure and the timers run on the thread that installed the hook.
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub fn installed() -> bool {
    STATE.with(|s| s.borrow().is_some())
}

pub fn install(hwnd: HWND) -> windows::core::Result<()> {
    // SAFETY: the hook procedure is a plain function of this module; the thread
    // pumps messages, which LL hooks require.
    let hook =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(win::instance()), 0)? };
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            hwnd,
            hook,
            phase: Phase::Idle,
        })
    });
    Ok(())
}

pub fn uninstall() {
    let Some(state) = STATE.with(|s| s.borrow_mut().take()) else {
        return;
    };
    // SAFETY: own timers and the hook installed above.
    unsafe {
        let _ = KillTimer(Some(state.hwnd), TIMER_PENDING);
        let _ = KillTimer(Some(state.hwnd), TIMER_HOLD);
        let _ = UnhookWindowsHookEx(state.hook);
    }
    // Do not leave a held-back LWin stuck.
    if let Phase::Pending { buffered } = state.phase {
        replay(&buffered);
    }
}

/// Handles the hook's timers; returns false for timers that are not ours.
pub fn on_timer(id: usize) -> bool {
    if id != TIMER_PENDING && id != TIMER_HOLD {
        return false;
    }
    STATE.with(|s| {
        let mut guard = s.borrow_mut();
        let Some(state) = guard.as_mut() else { return };
        // SAFETY: own one-shot timers.
        let _ = unsafe { KillTimer(Some(state.hwnd), id) };
        match (id, &mut state.phase) {
            (TIMER_PENDING, Phase::Pending { .. }) => {
                if let Phase::Pending { buffered } =
                    std::mem::replace(&mut state.phase, Phase::Idle)
                {
                    replay(&buffered);
                }
            }
            (TIMER_HOLD, Phase::CopilotDown { hold_fired }) => {
                *hold_fired = true;
                post(state.hwnd, COPILOT_HOLD_START);
            }
            _ => {}
        }
    });
    true
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.dwExtraInfo != REPLAY_MAGIC {
            let ev = KeyEvent {
                vk: info.vkCode,
                scan: info.scanCode,
                up: info.flags.contains(LLKHF_UP),
                extended: info.flags.contains(LLKHF_EXTENDED),
            };
            let swallow = STATE.with(|s| {
                s.borrow_mut()
                    .as_mut()
                    .is_some_and(|state| state.handle(ev))
            });
            if swallow {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: pass everything else on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

impl State {
    /// Returns true if the event must be swallowed.
    fn handle(&mut self, ev: KeyEvent) -> bool {
        match &mut self.phase {
            Phase::Idle => {
                if ev.vk == VK_LWIN && !ev.up {
                    self.phase = Phase::Pending { buffered: vec![ev] };
                    self.start_timer(TIMER_PENDING, PENDING_TIMEOUT_MS);
                    true
                } else {
                    false
                }
            }
            Phase::Pending { buffered } => {
                if ev.vk == VK_LSHIFT && !ev.up && buffered.len() == 1 {
                    buffered.push(ev);
                    true
                } else if ev.vk == VK_F23 && !ev.up && buffered.len() == 2 {
                    // The full chord: Windows never saw LWin/LShift go down, so it
                    // must not see them go up either.
                    self.kill_timer(TIMER_PENDING);
                    self.phase = Phase::CopilotDown { hold_fired: false };
                    self.start_timer(TIMER_HOLD, HOLD_MS);
                    true
                } else if ev.vk == VK_LWIN && !ev.up {
                    // Auto-repeat of a held Win key: keep waiting.
                    true
                } else {
                    // A normal Win shortcut. Replay what we held back together with
                    // this event, because injected events queue behind the current one.
                    let mut events = std::mem::take(buffered);
                    events.push(ev);
                    self.kill_timer(TIMER_PENDING);
                    self.phase = Phase::Idle;
                    replay(&events);
                    true
                }
            }
            Phase::CopilotDown { hold_fired } => {
                if ev.vk == VK_F23 && ev.up {
                    let fired = *hold_fired;
                    self.kill_timer(TIMER_HOLD);
                    post(
                        self.hwnd,
                        if fired {
                            COPILOT_HOLD_STOP
                        } else {
                            COPILOT_TAP
                        },
                    );
                    self.phase = Phase::Releasing {
                        lwin_up: false,
                        lshift_up: false,
                    };
                    true
                } else {
                    // F23 / modifier auto-repeat, or modifiers released first.
                    matches!(ev.vk, VK_F23 | VK_LWIN | VK_LSHIFT)
                }
            }
            Phase::Releasing { lwin_up, lshift_up } => {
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
                    self.phase = Phase::Idle;
                    if !swallow {
                        // The chord ended without its modifier key-ups; start clean.
                        return self.handle(ev);
                    }
                }
                swallow
            }
        }
    }

    fn start_timer(&self, id: usize, ms: u32) {
        // SAFETY: timer on our own window; re-arming an id replaces it.
        unsafe { SetTimer(Some(self.hwnd), id, ms, None) };
    }

    fn kill_timer(&self, id: usize) {
        // SAFETY: own timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), id) };
    }
}

fn post(hwnd: HWND, wparam: usize) {
    // SAFETY: posting to our own window.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_COPILOT_KEY, WPARAM(wparam), LPARAM(0)) };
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
    // SAFETY: `inputs` is a valid slice of keyboard INPUTs.
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}
