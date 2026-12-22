//! Win32 pieces Slint does not cover: window handle, icon, title bar colours,
//! the save dialog, opening folders, process memory and free disk space.

use std::path::{Path, PathBuf};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMWA_CAPTION_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_OVERWRITEPROMPT, FOS_STRICTFILETYPES, FileSaveDialog, IFileSaveDialog, SIGDN_FILESYSPATH,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON, SM_CXSMICON,
    SW_SHOWNORMAL, SendMessageW, GetSystemMetrics, IsWindowVisible, WM_SETICON,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

/// The native window behind a Slint window.
pub fn hwnd(window: &slint::Window) -> Option<HWND> {
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

pub fn is_visible(hwnd: HWND) -> bool {
    // SAFETY: a plain query; a stale handle only yields false.
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

/// Uses the icon embedded in the exe (resource 1) for the title bar and taskbar.
pub fn set_icon(hwnd: HWND) {
    // SAFETY: plain calls with a valid window; the shared icon handles live as long
    // as the module.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetrics(metric);
            if let Ok(icon) = LoadImageW(
                Some(module.into()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    }
}

/// Dark or light title bar in the colour of the window background, so the title
/// bar and the navigation pane read as one surface like in Windows 11 apps.
pub fn style_title_bar(hwnd: HWND, dark: bool) {
    let dark_flag = BOOL::from(dark);
    // COLORREF is 0x00BBGGRR.
    let caption: u32 = if dark { 0x0020_2020 } else { 0x00f3_f3f3 };
    // SAFETY: the attribute buffers live on the stack for the duration of the calls.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_flag as *const BOOL as *const _,
            size_of::<BOOL>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const u32 as *const _,
            size_of::<u32>() as u32,
        );
    }
}

/// Mica behind the window. Only visible where the renderer leaves the window
/// transparent, so it is opt-in (see README).
#[allow(dead_code)]
pub fn enable_mica(hwnd: HWND) -> bool {
    let kind = DWMSBT_MAINWINDOW;
    // SAFETY: as above.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &kind as *const _ as *const _,
            size_of_val(&kind) as u32,
        )
        .is_ok()
    }
}

/// Opens a folder in Explorer, or shows a file selected in its folder.
pub fn open_in_explorer(path: &Path) -> bool {
    if path.is_dir() {
        return shell_open(&HSTRING::from(path.as_os_str()), None);
    }
    let args = HSTRING::from(format!("/select,\"{}\"", path.display()));
    shell_open(&HSTRING::from("explorer.exe"), Some(&args))
}

/// Opens a file with its default program.
pub fn open_file(path: &Path) -> bool {
    shell_open(&HSTRING::from(path.as_os_str()), None)
}

fn shell_open(target: &HSTRING, args: Option<&HSTRING>) -> bool {
    // SAFETY: the strings outlive the call.
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            target,
            args.map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
            None,
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute reports success as a value greater than 32.
    r.0 as usize > 32
}

/// "Speichern unter" for a Markdown file. `None` if the user cancelled.
pub fn save_markdown_dialog(owner: Option<HWND>, suggested: &str) -> Option<PathBuf> {
    // SAFETY: COM calls on the UI thread; every pointer argument is valid for the
    // duration of its call, and the returned path is freed with CoTaskMemFree.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return None;
        }
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("Markdown (*.md)"),
                pszSpec: w!("*.md"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("Alle Dateien (*.*)"),
                pszSpec: w!("*.*"),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        let _ = dialog.SetDefaultExtension(w!("md"));
        let _ = dialog.SetFileName(&HSTRING::from(suggested));
        let _ = dialog.SetTitle(w!("Unterhaltung exportieren"));
        if let Ok(options) = dialog.GetOptions() {
            let _ = dialog.SetOptions(options | FOS_OVERWRITEPROMPT | FOS_STRICTFILETYPES);
        }
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = cts_core::from_wide_ptr(name.0);
        CoTaskMemFree(Some(name.0 as *const _));
        (!path.is_empty()).then(|| PathBuf::from(path))
    }
}

/// A file name derived from a conversation title.
pub fn safe_file_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    let mut name = words.join(" ");
    if name.chars().count() > 80 {
        name = name.chars().take(80).collect::<String>().trim_end().to_string();
    }
    let name = name.trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() {
        "Unterhaltung".into()
    } else {
        name
    }
}

/// Private bytes and working set of this process.
pub fn memory() -> (u64, u64) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the counters struct is sized and owned here.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    if ok.is_err() {
        return (0, 0);
    }
    (c.PrivateUsage as u64, c.WorkingSetSize as u64)
}

/// Free bytes for the current user on the volume holding `path` (or its nearest
/// existing parent).
pub fn free_disk_space(path: &Path) -> Option<u64> {
    let mut dir = path;
    while !dir.exists() {
        dir = dir.parent()?;
    }
    let mut free = 0u64;
    // SAFETY: the out-pointer is a local.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }
        .ok()
        .map(|_| free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_safe() {
        assert_eq!(safe_file_name("Was ist 2/3? <Test>"), "Was ist 2 3 Test");
        assert_eq!(safe_file_name("  ...  "), "Unterhaltung");
        assert_eq!(safe_file_name("Ende."), "Ende");
        assert_eq!(safe_file_name(&"x".repeat(200)).len(), 80);
    }

    #[test]
    fn memory_and_disk_queries_work() {
        let (private, ws) = memory();
        assert!(private > 0 && ws > 0);
        assert!(free_disk_space(&std::env::temp_dir().join("gibt-es-nicht")).is_some());
    }
}
