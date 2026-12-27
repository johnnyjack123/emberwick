//! Notification-area icon and its context menu.

use std::sync::Once;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetSystemMetrics, HICON, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadImageW, MF_SEPARATOR, MF_STRING, PostMessageW, SM_CXSMICON,
    SM_MENUDROPALIGNMENT, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
};
use windows::core::{HSTRING, PCSTR, PCWSTR, w};

use emberwick_core::app::{self, DISPLAY_NAME};
use emberwick_core::tr;

use crate::win;

const ICON_ID: u32 = 1;
/// Resource id of the icon in `res/emberwick.rc`.
const ICON_RESOURCE: u16 = 1;

pub enum MenuChoice {
    Circle,
    Assist,
    App,
    Quit,
}

const ID_CIRCLE: usize = 1;
const ID_ASSIST: usize = 2;
const ID_APP: usize = 3;
const ID_QUIT: usize = 4;

pub struct Tray {
    hwnd: HWND,
    callback: u32,
    icon: HICON,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND, callback: u32) -> Tray {
        Tray {
            hwnd,
            callback,
            icon: load_icon(),
            added: false,
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: self.callback,
            hIcon: self.icon,
            ..Default::default()
        };
        for (dst, src) in nid
            .szTip
            .iter_mut()
            .zip(DISPLAY_NAME.encode_utf16().take(127))
        {
            *dst = src;
        }
        nid
    }

    pub fn add(&mut self) -> bool {
        let mut nid = self.data();
        // SAFETY: `nid` is fully initialised and outlives the calls.
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                return false;
            }
            nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
        self.added = true;
        true
    }

    /// After an Explorer restart; the DPI may have changed with it.
    pub fn readd(&mut self) {
        self.added = false;
        self.replace_icon(load_icon());
        self.add();
    }

    pub fn remove(&mut self) {
        if self.added {
            let nid = self.data();
            // SAFETY: identifies our icon by window and id.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
    }

    fn replace_icon(&mut self, icon: HICON) {
        if !self.icon.is_invalid() {
            // SAFETY: we own the icon loaded by LoadImageW.
            let _ = unsafe { DestroyIcon(self.icon) };
        }
        self.icon = icon;
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
        self.replace_icon(HICON::default());
    }
}

fn load_icon() -> HICON {
    // SAFETY: plain metric queries and a resource load from our own module.
    unsafe {
        let size = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem());
        LoadImageW(
            Some(win::instance()),
            PCWSTR(ICON_RESOURCE as usize as *const u16),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

/// Shows the context menu at the given point and returns the choice.
/// `circle` and `assist`: whether those apps are switched on; an app that is off has no entry.
pub fn show_menu(hwnd: HWND, x: i32, y: i32, circle: bool, assist: bool) -> Option<MenuChoice> {
    static DARK_MENUS: Once = Once::new();
    DARK_MENUS.call_once(allow_dark_menus);

    // Built on every open, so it follows a language change without a restart.
    let items = [
        HSTRING::from(format!("&{}", app::SCREEN_SEARCH.get())),
        HSTRING::from(format!("&{}", app::ASSISTANT.get())),
        HSTRING::from(tr!("&Verlauf und Einstellungen", "&History and settings")),
        HSTRING::from(tr!("&Beenden", "&Quit")),
    ];
    // SAFETY: the menu is created, shown modally and destroyed within this function;
    // the item texts outlive it.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        if circle {
            let _ = AppendMenuW(menu, MF_STRING, ID_CIRCLE, &items[0]);
        }
        if assist {
            let _ = AppendMenuW(menu, MF_STRING, ID_ASSIST, &items[1]);
        }
        let _ = AppendMenuW(menu, MF_STRING, ID_APP, &items[2]);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, &items[3]);

        // Without this the menu does not close when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
            TPM_RIGHTALIGN
        } else {
            TPM_LEFTALIGN
        };
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | align,
            x,
            y,
            None,
            hwnd,
            None,
        );
        // Documented workaround so the next click on the icon opens the menu again.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match chosen.0 as usize {
            ID_CIRCLE => Some(MenuChoice::Circle),
            ID_ASSIST => Some(MenuChoice::Assist),
            ID_APP => Some(MenuChoice::App),
            ID_QUIT => Some(MenuChoice::Quit),
            _ => None,
        }
    }
}

/// Lets Win32 popup menus follow the system's dark mode. There is no documented API;
/// uxtheme ordinal 135 is `SetPreferredAppMode` (Windows 10 1903+, so every
/// Windows 11), and 136 is `FlushMenuThemes`. Both are used by Explorer-style apps.
fn allow_dark_menus() {
    const ALLOW_DARK: i32 = 1;
    // SAFETY: the ordinals have these signatures on all supported Windows versions;
    // if the exports are missing we simply keep light menus.
    unsafe {
        let Ok(uxtheme) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
        else {
            return;
        };
        if let Some(f) = GetProcAddress(uxtheme, PCSTR(135 as *const u8)) {
            let set_preferred_app_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_preferred_app_mode(ALLOW_DARK);
        }
        if let Some(f) = GetProcAddress(uxtheme, PCSTR(136 as *const u8)) {
            let flush_menu_themes: extern "system" fn() = std::mem::transmute(f);
            flush_menu_themes();
        }
    }
}
