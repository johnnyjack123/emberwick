//! Recognizes the Copilot key while the setup asks for it.
//!
//! Windows cannot tell whether a keyboard has the key, so the setup asks the user
//! to press it. The firmware sends it as LWin + LShift + F23. A low-level hook on
//! the dialog's thread sees F23 before the shell does and swallows it, so the
//! press does not also open Copilot or Search behind the setup. Installed only
//! while the question is on screen.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_UP, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL,
};

const VK_F23: u32 = 0x86;
/// Unassigned key, sent while Win is down so that releasing Win does not open
/// Start (the press of F23 that Windows would have seen is gone).
const VK_MASK: u16 = 0xE8;
/// Marks our own injected keys.
const OURS: usize = 0x0C09_5E70;

static DETECTED: AtomicBool = AtomicBool::new(false);
static HOOK: AtomicIsize = AtomicIsize::new(0);

pub fn start() -> windows::core::Result<()> {
    if HOOK.load(Ordering::SeqCst) != 0 {
        return Ok(());
    }
    DETECTED.store(false, Ordering::SeqCst);
    // SAFETY: the hook procedure is a plain function; the calling thread runs the
    // task dialog's message loop, which LL hooks need.
    let hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(hook_proc),
            Some(GetModuleHandleW(None)?.into()),
            0,
        )?
    };
    HOOK.store(hook.0 as isize, Ordering::SeqCst);
    Ok(())
}

pub fn stop() {
    let hook = HOOK.swap(0, Ordering::SeqCst);
    if hook != 0 {
        // SAFETY: installed by `start`.
        let _ = unsafe { UnhookWindowsHookEx(HHOOK(hook as *mut _)) };
    }
}

/// The key was pressed since `start`.
pub fn detected() -> bool {
    DETECTED.load(Ordering::SeqCst)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.vkCode == VK_F23 && info.dwExtraInfo != OURS {
            if !info.flags.contains(LLKHF_UP) {
                DETECTED.store(true, Ordering::SeqCst);
                mask_start_menu();
            }
            return LRESULT(1);
        }
    }
    // SAFETY: everything else passes on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn mask_start_menu() {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(VK_MASK),
                dwFlags: flags,
                dwExtraInfo: OURS,
                ..Default::default()
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    // SAFETY: a valid array of INPUT structures.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}
