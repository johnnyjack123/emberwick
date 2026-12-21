//! Spike: receive the Copilot key through Windows' official "Copilot hardware key
//! provider" mechanism instead of a keyboard hook.
//!
//! A packaged app (here: a sparse package, i.e. "packaged with external location")
//! declares the `com.microsoft.windows.copilotkeyprovider` app extension. Once the
//! user picks it in Settings, Windows either launches it via protocol activation
//! (`cts-copilotkey://?state=...`) or, if it is already running, sends the
//! registered window message straight to its window (the "fast path"). The
//! running daemon is exactly the second case, so the fast path is what we need.
//!
//! Usage: copilot-provider.exe [--visible] [--for <seconds>]

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, PROPERTYKEY, WPARAM,
};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::System::Variant::VT_UINT;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG,
    PostQuitMessage, RegisterClassW, SW_SHOWNORMAL, SetTimer, ShowWindow, TranslateMessage,
    WM_DESTROY, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{GUID, PWSTR, w};

/// Must match what we store under the fast-path property key; Microsoft's sample
/// uses WM_APP + 1, and the value only has to be unique within our window.
const WM_COPILOT: u32 = 0x8000 + 0x0001;

/// Property key the shell reads to find the fast-path message of a window
/// (from Microsoft's "Copilot hardware key state" sample).
const COPILOT_FASTPATH_KEY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x38652BCA_4329_4E74_86F9_39CF29345EEA),
    pid: 2,
};

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static LAST_EVENT: Mutex<Option<Instant>> = Mutex::new(None);

/// Logs to stdout and to a file next to the exe. A protocol activation starts the
/// exe without our terminal, so the file is the only reliable record.
fn log(msg: &str) {
    let ms = START.get().map(|s| s.elapsed().as_millis()).unwrap_or(0);
    let line = format!("[{:>7} ms] {msg}", ms);
    println!("{line}");
    if let Some(f) = LOG.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

fn package_identity() -> String {
    let mut len = 0u32;
    // First call only queries the required length.
    let _ = unsafe { GetCurrentPackageFullName(&mut len, None) };
    if len == 0 {
        return "keine Paket-Identität".into();
    }
    let mut buf = vec![0u16; len as usize];
    let rc = unsafe { GetCurrentPackageFullName(&mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    if rc.is_err() {
        return format!("keine Paket-Identität ({rc:?})");
    }
    String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize])
}

fn main() {
    START.set(Instant::now()).ok();
    if let Ok(exe) = std::env::current_exe() {
        let path = exe.with_file_name("copilot-provider.log");
        *LOG.lock().unwrap() = OpenOptions::new().create(true).append(true).open(path).ok();
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let visible = args.iter().any(|a| a == "--visible");
    let run_for = args
        .iter()
        .position(|a| a == "--for")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse::<u32>().ok());

    log(&format!(
        "Start, PID {}, Argumente: {:?}",
        std::process::id(),
        args
    ));
    log(&format!("Paket: {}", package_identity()));

    // Only one instance owns the fast-path window. A second start is a protocol
    // activation (app not running, or Windows decided not to use the fast path);
    // the real app would forward it to the running instance.
    let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\CircleToSearchCopilotProbe")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        log("Zweite Instanz (Protokoll-Aktivierung), beende mich.");
        return;
    }
    if let Some(uri) = args.iter().find(|a| a.starts_with("cts-copilotkey:")) {
        log(&format!("Per Protokoll gestartet: {uri}"));
    }

    unsafe {
        let instance = GetModuleHandleW(None).expect("GetModuleHandleW");
        let class = w!("CircleToSearchCopilotProbe");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("Circle to Search – Copilot-Test"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            420,
            160,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .expect("CreateWindowExW");

        match register_fast_path(hwnd) {
            Ok(()) => log(&format!(
                "Fast-Path registriert (WM_COPILOT = 0x{WM_COPILOT:04X}), Fenster {}",
                if visible { "sichtbar" } else { "unsichtbar" }
            )),
            Err(e) => log(&format!("Fast-Path-Registrierung fehlgeschlagen: {e}")),
        }
        if visible {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        if let Some(secs) = run_for {
            SetTimer(Some(hwnd), 1, secs * 1000, None);
        }

        log("Warte auf die Copilot-Taste … (kurz tippen und ~1 s halten)");
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    log("Beendet.");
}

fn register_fast_path(hwnd: HWND) -> windows::core::Result<()> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd)?;
        let mut value = PROPVARIANT::default();
        // Microsoft's sample stores the message as VT_UINT; match it exactly in
        // case the shell checks the variant type.
        (*value.Anonymous.Anonymous).vt = VT_UINT;
        (*value.Anonymous.Anonymous).Anonymous.uintVal = WM_COPILOT;
        store.SetValue(&COPILOT_FASTPATH_KEY, &value)?;
        store.Commit()
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COPILOT => {
            let now = Instant::now();
            let since = LAST_EVENT
                .lock()
                .unwrap()
                .replace(now)
                .map(|t| format!(" (+{} ms seit letztem Ereignis)", (now - t).as_millis()))
                .unwrap_or_default();
            let what = match wparam.0 {
                0 => "TAP  → Assistent",
                1 => "HOLD START → Circle to Search / Aufnahme",
                2 => "HOLD STOP",
                _ => "unbekannt",
            };
            log(&format!(">>> WM_COPILOT wParam={} lParam={}: {what}{since}", wparam.0, lparam.0));
            LRESULT(0)
        }
        WM_TIMER => {
            log("Zeit abgelaufen.");
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
