//! Start with Windows via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! The value is only written or deleted when it differs from the setting, so an idle
//! start does not touch the registry.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

use pilotlight_core::app::APP_ID;
use pilotlight_core::{info, warn};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub fn sync(enabled: bool) {
    let name = pilotlight_core::wide(APP_ID);
    let current = read(&name);
    if enabled {
        let Ok(exe) = std::env::current_exe() else {
            warn!("Autostart: eigener Pfad unbekannt");
            return;
        };
        let wanted = format!("\"{}\"", exe.display());
        if current.as_deref() == Some(wanted.as_str()) {
            return;
        }
        let data = pilotlight_core::wide(&wanted);
        // SAFETY: `data` is a null-terminated UTF-16 string of the given byte length.
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                PCWSTR(name.as_ptr()),
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
        };
        if rc == ERROR_SUCCESS {
            info!("Autostart eingetragen: {wanted}");
        } else {
            warn!("Autostart konnte nicht eingetragen werden: {rc:?}");
        }
    } else if current.is_some() {
        // SAFETY: plain call with valid strings.
        let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, PCWSTR(name.as_ptr())) };
        if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
            info!("Autostart entfernt");
        } else {
            warn!("Autostart konnte nicht entfernt werden: {rc:?}");
        }
    }
}

fn read(name: &[u16]) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `bytes` bytes; RRF_RT_REG_SZ guarantees null termination.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let chars = (bytes as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..chars]))
}
