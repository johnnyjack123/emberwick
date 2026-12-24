//! The programs in Start: desktop programs and packaged apps alike, as the shell's
//! Applications folder (`shell:AppsFolder`) lists them.

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT, SHGetKnownFolderItem,
    SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::Result;

use emberwick_core::files;

use super::results::AppEntry;

const CACHE_FILE: &str = "apps.json";

/// The list from the last start: shown at once, replaced when the shell has
/// listed the programs again.
pub fn load_cache() -> Option<Vec<AppEntry>> {
    let text = files::read_to_string(emberwick_core::paths::launcher_cache_dir().join(CACHE_FILE)).ok()?;
    let pairs: Vec<(String, String)> = serde_json::from_str(&text).ok()?;
    Some(pairs.into_iter().map(|(n, id)| AppEntry::new(n, id)).collect())
}

pub fn save_cache(apps: &[AppEntry]) -> std::result::Result<(), String> {
    let pairs: Vec<(&str, &str)> = apps.iter().map(|a| (a.name.as_str(), a.id.as_str())).collect();
    let json = serde_json::to_string(&pairs).map_err(|e| e.to_string())?;
    files::write(emberwick_core::paths::launcher_cache_dir().join(CACHE_FILE), json).map_err(|e| e.to_string())
}

/// Same names and ids in the same order.
pub fn same(a: &[AppEntry], b: &[AppEntry]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.name == y.name && x.id == y.id)
}

/// Entries that are in Start but nobody launches from a search box.
fn is_noise(name: &str) -> bool {
    let n = name.to_lowercase();
    ["uninstall", "deinstall", "readme", "liesmich"]
        .iter()
        .any(|w| n.contains(w))
}

/// Lists Start's programs; runs COM on the calling thread.
pub fn enumerate() -> Result<Vec<AppEntry>> {
    // SAFETY: COM is initialised for this thread and released at the end; every
    // string the shell returns is freed with CoTaskMemFree.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let out = list();
        if init.is_ok() {
            CoUninitialize();
        }
        out
    }
}

unsafe fn list() -> Result<Vec<AppEntry>> {
    // SAFETY: see `enumerate`.
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut apps = Vec::with_capacity(256);
        loop {
            let mut batch: [Option<IShellItem>; 64] = std::array::from_fn(|_| None);
            let mut fetched = 0u32;
            items.Next(&mut batch, Some(&mut fetched))?;
            if fetched == 0 {
                break;
            }
            for item in batch.iter().take(fetched as usize).flatten() {
                let (Some(name), Some(id)) = (name_of(item, SIGDN_NORMALDISPLAY), name_of(item, SIGDN_PARENTRELATIVEPARSING))
                else {
                    continue;
                };
                if !name.trim().is_empty() && !is_noise(&name) {
                    apps.push(AppEntry::new(name, id));
                }
            }
        }
        Ok(apps)
    }
}

unsafe fn name_of(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: the returned string is ours to free.
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_lists_programs_on_this_machine() {
        let t = std::time::Instant::now();
        let apps = enumerate().expect("Applications folder");
        eprintln!("{} Programme in {} ms", apps.len(), t.elapsed().as_millis());
        assert!(apps.len() > 5, "{apps:?}");
        assert!(apps.iter().all(|a| !a.name.is_empty() && !a.id.is_empty()));
        // Every Windows 11 has a packaged app or two (an AUMID has a `!`).
        assert!(apps.iter().any(|a| a.id.contains('!')), "no packaged app");
    }

    /// Where the time goes (run by hand: `--ignored --nocapture`).
    #[test]
    #[ignore]
    fn timing_breakdown() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let t = std::time::Instant::now();
            let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None).unwrap();
            let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems).unwrap();
            eprintln!("Ordner {} ms", t.elapsed().as_millis());
            let t = std::time::Instant::now();
            let mut all = Vec::new();
            loop {
                let mut batch: [Option<IShellItem>; 64] = std::array::from_fn(|_| None);
                let mut fetched = 0u32;
                items.Next(&mut batch, Some(&mut fetched)).unwrap();
                if fetched == 0 {
                    break;
                }
                all.extend(batch.into_iter().take(fetched as usize).flatten());
            }
            eprintln!("{} Einträge aufgezählt in {} ms", all.len(), t.elapsed().as_millis());
            let t = std::time::Instant::now();
            for i in &all {
                let _ = name_of(i, SIGDN_PARENTRELATIVEPARSING);
            }
            eprintln!("Kennungen {} ms", t.elapsed().as_millis());
            let t = std::time::Instant::now();
            for i in &all {
                let _ = name_of(i, SIGDN_NORMALDISPLAY);
            }
            eprintln!("Namen {} ms", t.elapsed().as_millis());
            let t = std::time::Instant::now();
            let again = enumerate().unwrap();
            eprintln!("zweiter Durchlauf {} ms ({})", t.elapsed().as_millis(), again.len());
        }
    }

    #[test]
    fn uninstallers_are_left_out() {
        assert!(is_noise("Uninstall Foo"));
        assert!(is_noise("Foo deinstallieren"));
        assert!(!is_noise("Rechner"));
    }
}
