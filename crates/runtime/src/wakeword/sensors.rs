//! When the microphone may be open: only in the unlocked session with the screen
//! on, not while another program records (a call, a voice recorder), and with
//! "only on mains power" only then. Lock and display state come as window messages
//! to a hidden message-only window; the rest is polled every two seconds.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Power::{
    POWERBROADCAST_SETTING, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSFreeMemory,
    WTSINFOEXW, WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx,
    WTSUnRegisterSessionNotification,
};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, MSG, PBT_POWERSETTINGCHANGE,
    PostMessageW, RegisterClassW, SetWindowLongPtrW, WINDOW_EX_STYLE, WM_CLOSE, WM_POWERBROADCAST,
    WM_WTSSESSION_CHANGE, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

/// Why the microphone stays closed, most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    Paused,
    Locked,
    ScreenOff,
    MicrophoneBusy,
    Battery,
}

impl Block {
    pub fn id(self) -> &'static str {
        match self {
            Block::Paused => "paused",
            Block::Locked => "locked",
            Block::ScreenOff => "screen_off",
            Block::MicrophoneBusy => "microphone_busy",
            Block::Battery => "battery",
        }
    }
}

/// One look at everything that decides it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Conditions {
    pub paused: bool,
    pub locked: bool,
    pub screen_off: bool,
    pub microphone_busy: bool,
    pub on_battery: bool,
}

impl Conditions {
    /// `only_on_ac`: every active subscription wants mains power.
    pub fn block(&self, only_on_ac: bool) -> Option<Block> {
        if self.paused {
            Some(Block::Paused)
        } else if self.locked {
            Some(Block::Locked)
        } else if self.screen_off {
            Some(Block::ScreenOff)
        } else if self.microphone_busy {
            Some(Block::MicrophoneBusy)
        } else if only_on_ac && self.on_battery {
            Some(Block::Battery)
        } else {
            None
        }
    }
}

/// Lock and display state from window messages, kept up to date by a thread with a
/// message-only window until dropped.
pub struct Session {
    state: Arc<Flags>,
    hwnd: Arc<AtomicIsize>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Flags {
    locked: AtomicBool,
    screen_off: AtomicBool,
}

const WTS_SESSION_LOCK: u32 = 7;
const WTS_SESSION_UNLOCK: u32 = 8;
const WTS_SESSIONSTATE_LOCK: u32 = 0;

impl Session {
    pub fn start() -> Self {
        let state = Arc::new(Flags::default());
        state.locked.store(session_locked(), Ordering::Relaxed);
        let hwnd = Arc::new(AtomicIsize::new(0));
        let (s, h) = (state.clone(), hwnd.clone());
        let thread = std::thread::Builder::new()
            .name("wakeword-session".into())
            .stack_size(64 * 1024)
            .spawn(move || window_thread(&s, &h))
            .ok();
        Self {
            state,
            hwnd,
            thread,
        }
    }

    pub fn locked(&self) -> bool {
        self.state.locked.load(Ordering::Relaxed)
    }

    pub fn screen_off(&self) -> bool {
        self.state.screen_off.load(Ordering::Relaxed)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The window may not exist yet; the thread checks again before its loop.
        for _ in 0..50 {
            let h = self.hwnd.load(Ordering::Acquire);
            if h != 0 {
                // SAFETY: posting to a window of our own thread; it destroys itself.
                let _ = unsafe { PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                break;
            }
            if self.thread.as_ref().is_none_or(|t| t.is_finished()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The session's lock state at this moment.
fn session_locked() -> bool {
    let mut buf = windows::core::PWSTR::null();
    let mut len = 0u32;
    // SAFETY: Windows allocates the buffer; it is freed below.
    unsafe {
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut len,
        )
        .is_err()
            || buf.is_null()
        {
            return false;
        }
        let info = &*(buf.0 as *const WTSINFOEXW);
        let locked = info.Level == 1
            && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK;
        WTSFreeMemory(buf.0 as _);
        locked
    }
}

fn window_thread(state: &Arc<Flags>, hwnd_out: &AtomicIsize) {
    // SAFETY: a message-only window of this thread; the flags outlive it (`Arc` kept
    // by this thread), and the pointer stored in it is cleared before it goes.
    unsafe {
        let class = w!("EmberwickWakewordSession");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: class,
            ..Default::default()
        };
        // A second registration (listener restarted) fails harmlessly.
        let _ = RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        ) else {
            emberwick_core::warn!("Weckwort: Fenster für Sperr- und Bildschirmzustand fehlt");
            return;
        };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::as_ptr(state) as isize);
        let session = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_ok();
        // Sends the current display state at once.
        let display = RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
        .ok();
        hwnd_out.store(hwnd.0 as isize, Ordering::Release);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_CLOSE {
                break;
            }
            DispatchMessageW(&msg);
        }
        if let Some(h) = display {
            let _ = UnregisterPowerSettingNotification(h);
        }
        if session {
            let _ = WTSUnRegisterSessionNotification(hwnd);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the pointer was set by `window_thread` and stays valid while the window lives.
    let flags = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Flags).as_ref() };
    if let Some(flags) = flags {
        match msg {
            WM_WTSSESSION_CHANGE => match wp.0 as u32 {
                WTS_SESSION_LOCK => flags.locked.store(true, Ordering::Relaxed),
                WTS_SESSION_UNLOCK => flags.locked.store(false, Ordering::Relaxed),
                _ => {}
            },
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE && lp.0 != 0 => {
                // SAFETY: for PBT_POWERSETTINGCHANGE, lParam points to the setting.
                let s = unsafe { &*(lp.0 as *const POWERBROADCAST_SETTING) };
                if s.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && s.DataLength >= 1 {
                    // 0 off, 1 on, 2 dimmed (still visible).
                    flags.screen_off.store(s.Data[0] == 0, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
    // SAFETY: default handling.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Whether another program has the microphone open right now, from the privacy
/// settings' usage records (`CapabilityAccessManager`), which also drive the
/// microphone icon in the taskbar. Our own programs are skipped: the assistant pauses
/// the wake word itself. Records older than 12 hours with no end are left over from a
/// crash and ignored.
pub fn microphone_busy() -> bool {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_QWORD, RegCloseKey, RegEnumKeyExW,
        RegGetValueW, RegOpenKeyExW,
    };
    use windows::core::{HSTRING, PWSTR};
    const BASE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
    let own = emberwick_core::app::APP_ID.to_lowercase();
    let now = filetime_now();
    let stale = 12 * 3600 * 10_000_000u64;

    fn qword(key: HKEY, name: &str, value: &str) -> Option<u64> {
        let mut v = 0u64;
        let mut size = 8u32;
        // SAFETY: reads one QWORD into a local.
        unsafe {
            RegGetValueW(
                key,
                &HSTRING::from(name),
                &HSTRING::from(value),
                RRF_RT_REG_QWORD,
                None,
                Some(&mut v as *mut u64 as *mut _),
                Some(&mut size),
            )
            .ok()
            .ok()?;
        }
        Some(v)
    }

    // Both the packaged apps (direct subkeys) and the classic programs (`NonPackaged`).
    for sub in [BASE.to_string(), format!(r"{BASE}\NonPackaged")] {
        let mut key = HKEY::default();
        // SAFETY: opens a key for reading; closed below.
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(sub.as_str()),
                None,
                KEY_READ,
                &mut key,
            )
        }
        .is_err()
        {
            continue;
        }
        let mut busy = false;
        let mut name = [0u16; 512];
        for i in 0.. {
            let mut len = name.len() as u32;
            // SAFETY: enumerates into a local buffer.
            let r = unsafe {
                RegEnumKeyExW(
                    key,
                    i,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if r.is_err() {
                break;
            }
            let entry = String::from_utf16_lossy(&name[..len as usize]);
            if entry == "NonPackaged" || entry.to_lowercase().contains(&own) {
                continue;
            }
            let (Some(start), Some(stop)) = (
                qword(key, &entry, "LastUsedTimeStart"),
                qword(key, &entry, "LastUsedTimeStop"),
            ) else {
                continue;
            };
            if start != 0 && stop == 0 && now.saturating_sub(start) < stale {
                busy = true;
                break;
            }
        }
        // SAFETY: opened above.
        let _ = unsafe { RegCloseKey(key) };
        if busy {
            return true;
        }
    }
    false
}

fn filetime_now() -> u64 {
    super::store::now_ms() * 10_000 + 116_444_736_000_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_important_reason_wins() {
        let mut c = Conditions::default();
        assert_eq!(c.block(true), None);
        c.on_battery = true;
        assert_eq!(c.block(false), None);
        assert_eq!(c.block(true), Some(Block::Battery));
        c.microphone_busy = true;
        assert_eq!(c.block(true), Some(Block::MicrophoneBusy));
        c.screen_off = true;
        c.locked = true;
        assert_eq!(c.block(false), Some(Block::Locked));
        c.paused = true;
        assert_eq!(c.block(false), Some(Block::Paused));
    }

    #[test]
    fn reading_the_usage_records_does_not_fail() {
        // Whatever the machine does right now; the call must simply return.
        let _ = microphone_busy();
        let _ = session_locked();
    }
}
