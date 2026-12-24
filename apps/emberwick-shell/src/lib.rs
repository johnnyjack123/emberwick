//! The Explorer context menu entry on folders, "Search with Emberwick": an in-process
//! COM server (`emberwick_shell.dll`) that Explorer loads through the sparse package
//! (`windows.fileExplorerContextMenus` in `packaging/AppxManifest.xml`). Invoking it
//! starts `emberwick.exe --launcher --folder <folder>` from the DLL's own folder.
//!
//! This code runs inside explorer.exe, on the thread that builds the menu. It starts no
//! thread, writes no log and reads only the settings (for the language). Every entry
//! point catches panics: the `shell` profile unwinds, and a panic unwinding into
//! Explorer would abort it.

// link.exe wants COM's well-known exports marked PRIVATE (LNK4104), which rustc's
// generated export list cannot say; the exports work as they are.
#![allow(linker_messages)]

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock, PoisonError};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER,
    E_UNEXPECTED, HMODULE, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl, IServiceProvider,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl};
use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECS_ENABLED, ECS_HIDDEN, IEnumExplorerCommand, IExplorerCommand,
    IExplorerCommand_Impl, IFolderView, IShellItem, IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH,
};
use windows::core::{
    BOOL, Error, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement,
};

use emberwick_core::app;
use emberwick_core::config::Config;
use emberwick_core::files;
use emberwick_core::i18n::{self, Lang};

#[cfg(test)]
mod tests;

/// The COM class Explorer creates for the menu entry.
pub const CLSID: GUID = GUID::from_u128(app::EXPLORER_COMMAND_CLSID);

// Live objects and server locks. With both at zero Explorer may unload the DLL, so an
// update or an uninstall finds the file free sooner.
static OBJECTS: AtomicUsize = AtomicUsize::new(0);
static LOCKS: AtomicUsize = AtomicUsize::new(0);

/// Counts an object for `DllCanUnloadNow`, from creation to the last release.
struct Counted;

impl Counted {
    fn new() -> Counted {
        OBJECTS.fetch_add(1, Ordering::SeqCst);
        Counted
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs the body of an entry point; a panic becomes `E_UNEXPECTED` instead of
/// unwinding into Explorer.
fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_UNEXPECTED.into()))
}

/// COM asks for the class factory of [`CLSID`].
///
/// # Safety
/// COM's contract: `rclsid` and `riid` point to GUIDs and `ppv` to an out pointer.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    guard(|| {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked above; COM expects null on failure.
        unsafe { *ppv = std::ptr::null_mut() };
        if rclsid.is_null() || riid.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: checked for null; the caller passes a GUID.
        if unsafe { *rclsid } != CLSID {
            return Err(CLASS_E_CLASSNOTAVAILABLE.into());
        }
        let factory: IClassFactory = Factory {
            _counted: Counted::new(),
        }
        .into();
        // SAFETY: `riid` and `ppv` checked above.
        unsafe { factory.query(riid, ppv) }.ok()
    })
    .map_or_else(|e| e.code(), |()| S_OK)
}

/// Whether Explorer may unload the DLL: no object and no lock is left.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::SeqCst) == 0 && LOCKS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[implement(IClassFactory)]
struct Factory {
    _counted: Counted,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> Result<()> {
        guard(|| {
            if ppv.is_null() || riid.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: checked above.
            unsafe { *ppv = std::ptr::null_mut() };
            if !outer.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let command: IExplorerCommand = SearchFolder::new().into();
            // SAFETY: `riid` and `ppv` checked above.
            unsafe { command.query(riid, ppv) }.ok()
        })
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        guard(|| {
            if lock.as_bool() {
                LOCKS.fetch_add(1, Ordering::SeqCst);
            } else {
                let _ = LOCKS.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            }
            Ok(())
        })
    }
}

/// The menu entry. Explorer creates one per menu on its UI thread
/// (`ThreadingModel="STA"` in the manifest) and calls it only there.
#[implement(IExplorerCommand, IObjectWithSite)]
struct SearchFolder {
    site: Site,
    lang: OnceLock<Lang>,
    _counted: Counted,
}

/// What Explorer hands over with `IObjectWithSite`; for the background of an open
/// folder it leads to that folder.
struct Site(Mutex<Option<IUnknown>>);

// SAFETY: the object lives in a single-threaded apartment, so COM calls it only on the
// thread that created it, and the site never crosses to another thread.
unsafe impl Send for Site {}
// SAFETY: as above.
unsafe impl Sync for Site {}

impl SearchFolder {
    fn new() -> SearchFolder {
        SearchFolder {
            site: Site(Mutex::new(None)),
            lang: OnceLock::new(),
            _counted: Counted::new(),
        }
    }

    /// Read once per menu: Explorer asks for the title more than once.
    fn lang(&self) -> Lang {
        *self.lang.get_or_init(settings_lang)
    }

    fn site(&self) -> Option<IUnknown> {
        self.site
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The folder to search: the one selected item or, with none selected, the folder
    /// whose background was clicked. `None` hides the entry: several items (which one
    /// would it search?), files, zip folders and places that are no folder on disk
    /// (This PC, libraries).
    fn folder(&self, items: Option<&IShellItemArray>) -> Option<PathBuf> {
        let selected = match items {
            // SAFETY: plain calls on the array Explorer passed.
            Some(a) => match unsafe { a.GetCount() }.ok()? {
                0 => None,
                1 => Some(unsafe { a.GetItemAt(0) }.ok()?),
                _ => return None,
            },
            None => None,
        };
        let item = match selected {
            Some(item) => item,
            None => background(&self.site()?)?,
        };
        folder_path(&item)
    }
}

impl IExplorerCommand_Impl for SearchFolder_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| co_string(&title(self.lang())))
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| co_string(&icon(&own_dir().ok_or_else(|| Error::from(E_FAIL))?)))
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID)
    }

    fn GetState(&self, items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        guard(|| {
            let state = if self.folder(items.as_ref()).is_some() {
                ECS_ENABLED
            } else {
                ECS_HIDDEN
            };
            Ok(state.0 as u32)
        })
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _bind: Ref<IBindCtx>) -> Result<()> {
        guard(|| {
            let folder = self
                .folder(items.as_ref())
                .ok_or_else(|| Error::from(E_INVALIDARG))?;
            let dir = own_dir().ok_or_else(|| Error::from(E_FAIL))?;
            launch(&Launch::new(&dir, &folder))
        })
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

impl IObjectWithSite_Impl for SearchFolder_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        guard(|| {
            *self.site.0.lock().unwrap_or_else(PoisonError::into_inner) = site.cloned();
            Ok(())
        })
    }

    fn GetSite(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        guard(|| {
            if ppv.is_null() || riid.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: checked above.
            unsafe { *ppv = std::ptr::null_mut() };
            match self.site() {
                // SAFETY: `riid` and `ppv` checked above.
                Some(site) => unsafe { site.query(riid, ppv) }.ok(),
                None => Err(E_FAIL.into()),
            }
        })
    }
}

/// The folder shown in the view that owns the menu (the background of an open folder).
fn background(site: &IUnknown) -> Option<IShellItem> {
    let services: IServiceProvider = site.cast().ok()?;
    // SAFETY: plain COM calls; SID_SFolderView is IID_IFolderView (shlguid.h).
    unsafe {
        let view: IFolderView = services.QueryService(&IFolderView::IID).ok()?;
        view.GetFolder::<IShellItem>().ok()
    }
}

/// The path of a folder on disk, or `None` for anything else.
fn folder_path(item: &IShellItem) -> Option<PathBuf> {
    let wanted = SFGAO_FILESYSTEM | SFGAO_FOLDER;
    // SAFETY: plain call; S_FALSE (not all attributes) still fills in the ones that apply.
    let attrs = unsafe { item.GetAttributes(wanted | SFGAO_STREAM) }.ok()?;
    // A zip file is a folder and a stream at once: Explorer browses it, Windows Search
    // does not look inside.
    if attrs & wanted != wanted || attrs & SFGAO_STREAM == SFGAO_STREAM {
        return None;
    }
    // SAFETY: on success the string is ours and freed once below.
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const c_void));
        path.filter(|p| !p.is_empty()).map(PathBuf::from)
    }
}

/// The entry's title in `lang`.
pub fn title(lang: Lang) -> String {
    let _scope = i18n::scoped(lang);
    app::explorer_command_title()
}

/// The language the settings choose (`general.language`; `auto` follows Windows).
fn settings_lang() -> Lang {
    static INIT: Once = Once::new();
    INIT.call_once(|| files::init(files::Role::Shell));
    i18n::resolve(Config::load().config.general.language)
}

/// The icon of `emberwick.exe` next to the DLL (resource 1, `apps/emberwick/res/emberwick.rc`).
pub fn icon(dir: &Path) -> String {
    format!("{},-1", dir.join(app::EXE_NAME).display())
}

/// A string Explorer frees with `CoTaskMemFree`.
fn co_string(s: &str) -> Result<PWSTR> {
    // SAFETY: the HSTRING outlives the copy.
    unsafe { SHStrDupW(&HSTRING::from(s)) }
}

/// The folder this DLL lies in, which also holds `emberwick.exe`.
fn own_dir() -> Option<PathBuf> {
    let mut module = HMODULE::default();
    // SAFETY: the address belongs to this module; no reference is taken on it.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(own_dir as *const () as *const u16),
            &mut module,
        )
        .ok()?;
    }
    let mut buf = vec![0u16; 32 * 1024];
    // SAFETY: the buffer and its length are passed together.
    let n = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    PathBuf::from(OsString::from_wide(&buf[..n]))
        .parent()
        .map(Path::to_path_buf)
}

/// The launcher, limited to one folder: `emberwick.exe --launcher --via explorer
/// --folder <folder>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub exe: PathBuf,
    pub command_line: String,
    /// The DLL's folder, not the clicked one: a working folder cannot be deleted or
    /// renamed while the launcher runs.
    pub current_dir: PathBuf,
}

impl Launch {
    pub fn new(dir: &Path, folder: &Path) -> Launch {
        let exe = dir.join(app::EXE_NAME);
        let args = [
            app::ARG_LAUNCHER,
            app::ARG_VIA,
            app::VIA_EXPLORER,
            app::ARG_FOLDER,
        ];
        let mut command_line = quote(&exe.to_string_lossy());
        for a in args {
            command_line.push(' ');
            command_line.push_str(a);
        }
        command_line.push(' ');
        command_line.push_str(&quote(&folder.to_string_lossy()));
        Launch {
            exe,
            command_line,
            current_dir: dir.to_path_buf(),
        }
    }
}

/// One argument as the C runtime (and Rust's `std::env::args`) splits command lines:
/// in quotes, with the backslashes before a quote, and before the closing one, doubled.
/// `C:\` must not become `C:"`.
pub fn quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Starts the launcher without handing it any of Explorer's handles.
#[cfg(not(test))]
fn launch(l: &Launch) -> Result<()> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        CREATE_DEFAULT_ERROR_MODE, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    let exe = HSTRING::from(l.exe.as_os_str());
    let dir = HSTRING::from(l.current_dir.as_os_str());
    let mut line: Vec<u16> = l.command_line.encode_utf16().chain(Some(0)).collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: every buffer lives until the call returns; the command line is writable as
    // CreateProcessW requires; both handles it returns are closed below.
    unsafe {
        CreateProcessW(
            &exe,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_DEFAULT_ERROR_MODE,
            None,
            &dir,
            &startup,
            &mut info,
        )?;
        // Explorer holds the foreground; the launcher's window may take it over.
        let _ = AllowSetForegroundWindow(info.dwProcessId);
        let _ = CloseHandle(info.hThread);
        let _ = CloseHandle(info.hProcess);
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// What `Invoke` would have started on this test thread.
    static LAUNCHED: std::cell::RefCell<Vec<Launch>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tests record the launch instead of starting a launcher.
#[cfg(test)]
fn launch(l: &Launch) -> Result<()> {
    LAUNCHED.with(|v| v.borrow_mut().push(l.clone()));
    Ok(())
}
