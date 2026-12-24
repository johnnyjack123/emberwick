//! Win32 pieces of the setup: folders, registry, processes, shortcut, elevation,
//! the certificate store and the Copilot key setting.
//!
//! These functions do what they say. Whether a change may happen at all (dry run)
//! is decided by the callers through `Env::change`.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS,
    GetLastError, HWND, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Security::Cryptography::{
    CERT_FIND_EXISTING, CERT_OPEN_STORE_FLAGS, CERT_STORE_ADD_USE_EXISTING,
    CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG,
    CERT_SYSTEM_STORE_LOCAL_MACHINE, CertAddEncodedCertificateToStore, CertCloseStore,
    CertCreateCertificateContext, CertFindCertificateInStore, CertFreeCertificateContext,
    CertOpenStore, HCERTSTORE, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW, RegDeleteTreeW, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW, RegSetKeyValueW,
};
use windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetExitCodeProcess, INFINITE, IsWow64Process2, OpenProcess,
    PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
    WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, KF_FLAG_DONT_VERIFY, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHGetKnownFolderPath, ShellExecuteExW, ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SW_SHOWNORMAL};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, PWSTR, w};

use emberwick_core::hotkey::Chord;

// ---------------------------------------------------------------------------
// Folders
// ---------------------------------------------------------------------------

/// A known folder's path, without creating it.
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: on success the buffer is ours and freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?;
        let path = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        path.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

pub fn is_inside(path: &Path, dir: &Path) -> bool {
    // Short names would make the same folder look like two (`RUNNER~1` and `runneradmin`).
    let norm = |p: &Path| {
        let mut s = emberwick_core::files::long_path(p)
            .to_string_lossy()
            .replace('/', "\\")
            .to_lowercase();
        if !s.ends_with('\\') {
            s.push('\\');
        }
        s
    };
    norm(path).starts_with(&norm(dir))
}

// ---------------------------------------------------------------------------
// Registry (HKCU only: the setup never writes machine-wide)
// ---------------------------------------------------------------------------

fn win32(rc: WIN32_ERROR, what: &str) -> Result<(), String> {
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "{what}: {}",
            windows::core::Error::from(rc.to_hresult()).message()
        ))
    }
}

pub fn reg_string(subkey: &str, name: &str) -> Option<String> {
    reg_string_in(HKEY_CURRENT_USER, subkey, name)
}

fn reg_string_in(root: HKEY, subkey: &str, name: &str) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `bytes` bytes; RRF_RT_REG_SZ guarantees null termination.
    let rc = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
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

pub fn reg_dword(subkey: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut bytes = 4u32;
    // SAFETY: a DWORD-sized out buffer.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut bytes),
        )
    };
    (rc == ERROR_SUCCESS).then_some(value)
}

/// Creates the key if needed.
pub fn set_reg_string(subkey: &str, name: &str, value: &str) -> Result<(), String> {
    let data = emberwick_core::wide(value);
    // SAFETY: `data` is a null-terminated UTF-16 string of the given byte length.
    let rc = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
    };
    win32(rc, name)
}

pub fn set_reg_dword(subkey: &str, name: &str, value: u32) -> Result<(), String> {
    // SAFETY: a DWORD of four bytes.
    let rc = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            REG_DWORD.0,
            Some((&value as *const u32).cast()),
            4,
        )
    };
    win32(rc, name)
}

/// Deleting what is not there is fine.
pub fn delete_reg_value(subkey: &str, name: &str) -> Result<(), String> {
    // SAFETY: plain call with valid strings.
    let rc = unsafe {
        RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
        )
    };
    if rc == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    win32(rc, name)
}

/// The names of the subkeys of `HKEY_CLASSES_ROOT\<subkey>` (machine and user
/// classes merged), read only; none if it is missing.
pub fn classes_subkeys(subkey: &str) -> Vec<String> {
    let mut key = HKEY::default();
    // SAFETY: the key is closed below; the buffer length is passed along.
    unsafe {
        if RegOpenKeyExW(HKEY_CLASSES_ROOT, &HSTRING::from(subkey), None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut names = Vec::new();
        let mut buf = vec![0u16; 512];
        for i in 0.. {
            let mut len = buf.len() as u32;
            let rc = RegEnumKeyExW(key, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None);
            if rc != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        let _ = RegCloseKey(key);
        names
    }
}

/// Deletes the key with its values and subkeys; a missing key is fine.
pub fn delete_reg_key(subkey: &str) -> Result<(), String> {
    // SAFETY: plain call with a valid string.
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(subkey)) };
    if rc == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    win32(rc, subkey)
}

// ---------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------

pub struct Process {
    pub pid: u32,
    pub path: PathBuf,
}

fn image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: the handle is closed below; the buffer length is passed along.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        ok.ok()?;
        Some(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
    }
}

/// Processes whose program lies inside `dir`.
pub fn processes_in(dir: &Path) -> Vec<Process> {
    let mut out = Vec::new();
    // SAFETY: snapshot handle closed below; the entry carries its size.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            if pid != std::process::id()
                && let Some(path) = image_path(pid)
                && is_inside(&path, dir)
            {
                out.push(Process { pid, path });
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// The running resident process, found by its window like `emberwick.exe --quit` does.
pub fn daemon_process() -> Option<Process> {
    let hwnd = emberwick_core::ipc::find_daemon()?;
    let mut pid = 0u32;
    // SAFETY: plain query.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let path = image_path(pid)?;
    Some(Process { pid, path })
}

/// Waits until `pid` has exited; false on timeout.
pub fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    // SAFETY: handle closed below.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        let rc = WaitForSingleObject(h, timeout.as_millis() as u32);
        let _ = CloseHandle(h);
        rc == WAIT_OBJECT_0
    }
}

/// Waits until no program from `dir` runs any more (workers end with the daemon).
pub fn wait_until_none_in(dir: &Path, timeout: Duration) -> Vec<Process> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = processes_in(dir);
        if left.is_empty() || Instant::now() >= deadline {
            return left;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Starts a program normally (not elevated), detached from the setup.
pub fn start(exe: &Path, args: &[&str]) -> Result<(), String> {
    std::process::Command::new(exe)
        .args(args)
        .current_dir(exe.parent().unwrap_or(Path::new(".")))
        .spawn()
        .map(drop)
        .map_err(|e| format!("{}: {e}", exe.display()))
}

// ---------------------------------------------------------------------------
// Shell
// ---------------------------------------------------------------------------

/// Initializes COM for shortcuts on the calling thread (once per thread is enough).
pub fn com_init() {
    // SAFETY: plain call; repeated calls only bump a counter.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
}

/// For worker threads: blocking on WinRT operations is safe in the MTA. A later
/// `com_init` on the same thread then keeps the MTA.
pub fn com_init_mta() {
    // SAFETY: plain call, once per thread.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Holds a named mutex for the life of the process; `None` if another process
/// has it already.
pub fn single_instance(name: &str) -> Option<OwnedHandle> {
    // SAFETY: plain call; the handle is closed by OwnedHandle.
    unsafe {
        let h = CreateMutexW(None, false, &HSTRING::from(name)).ok()?;
        let owned = OwnedHandle::from_raw_handle(h.0);
        (GetLastError() != ERROR_ALREADY_EXISTS).then_some(owned)
    }
}

pub fn create_shortcut(link: &Path, target: &Path, description: &str) -> Result<(), String> {
    com_init();
    if let Some(dir) = link.parent() {
        emberwick_core::files::create_owned_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // The shell writes the file itself; it gets only a path this process may write.
    emberwick_core::files::check_new_file(link)
        .map_err(|e| format!("{}: {e}", link.display()))?;
    let fail = |e: windows::core::Error| {
        emberwick_core::tr!(
            "Verknüpfung {path}: {e}",
            "Shortcut {path}: {e}",
            path = link.display(),
            e = e.message()
        )
    };
    // SAFETY: COM calls on an object we own; strings outlive the calls.
    unsafe {
        let sl: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(fail)?;
        sl.SetPath(&HSTRING::from(target.as_os_str()))
            .map_err(fail)?;
        if let Some(dir) = target.parent() {
            sl.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))
                .map_err(fail)?;
        }
        sl.SetDescription(&HSTRING::from(description))
            .map_err(fail)?;
        let file: IPersistFile = sl.cast().map_err(fail)?;
        file.Save(&HSTRING::from(link.as_os_str()), true)
            .map_err(fail)?;
    }
    Ok(())
}

pub fn open(target: &str) -> bool {
    // SAFETY: plain call; strings outlive it.
    let rc = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(target),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    rc.0 as isize > 32
}

pub enum Elevation {
    Done(u32),
    /// The user said no to the UAC prompt.
    Declined,
    Failed(String),
}

/// Runs `exe args` elevated and waits for it. The UAC prompt belongs to `owner`.
pub fn run_elevated(exe: &Path, args: &str, owner: Option<HWND>) -> Elevation {
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: owner.unwrap_or_default(),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    // SAFETY: `info` and its strings outlive the call; the process handle is closed below.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Elevation::Declined;
            }
            return Elevation::Failed(e.message());
        }
        if info.hProcess.is_invalid() {
            return Elevation::Failed("kein Prozess".into());
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Elevation::Done(code)
    }
}

/// Deletes `exe` (this program), the ownership marker and then `dir` a few seconds
/// after this process has exited: a running exe cannot delete itself or its folder.
///
/// cmd runs outside the guard, so it gets only these two file names and a plain
/// `rd`, which removes the folder only if it is empty: whatever else is in it then
/// (a file still in use) stays, and so does the folder. The caller has emptied the
/// folder through the guard and checked its marker.
pub fn delete_after_exit(dir: &Path, exe: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let quote = |p: &Path| {
        let s = p.display().to_string();
        // A quote would end the argument early; the computed paths never contain one.
        if s.contains('"') {
            return Err(format!("{s}: Anführungszeichen im Pfad"));
        }
        Ok(format!("\"{s}\""))
    };
    if !is_inside(exe, dir) {
        return Err(format!("{} liegt nicht in {}", exe.display(), dir.display()));
    }
    let marker = dir.join(emberwick_core::files::MARKER);
    // cmd strips the outer quotes of /c and keeps the inner ones around the paths.
    let line = format!(
        "/d /c \"ping -n 4 127.0.0.1 >nul & del /f /q {} & del /f /q /a {} & rd {}\"",
        quote(exe)?,
        quote(&marker)?,
        quote(dir)?
    );
    std::process::Command::new("cmd.exe")
        .raw_arg(line)
        // Not inside the folder, or `rd` could not remove it.
        .current_dir(dir.parent().unwrap_or(dir))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Runs `cmd.exe /d /c <line>` once at the user's next sign-in (HKCU `RunOnce`), for
/// what this process cannot delete now: a DLL Explorer still has loaded. Windows
/// documents a limit of 260 characters for these commands; a longer one is refused.
pub fn run_once(name: &str, line: &str) -> Result<(), String> {
    let command = format!("cmd.exe /d /c {line}");
    if command.chars().count() >= 260 {
        return Err(format!("Befehl für RunOnce zu lang ({} Zeichen)", command.chars().count()));
    }
    set_reg_string(RUN_ONCE_KEY, name, &command)
}

pub const RUN_ONCE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";

/// Whether this program runs natively and not emulated (an x64 setup on an ARM64
/// PC): only then can Explorer load a DLL built like it.
pub fn runs_natively() -> bool {
    let (mut process, mut native) = (IMAGE_FILE_MACHINE::default(), IMAGE_FILE_MACHINE::default());
    // SAFETY: plain call with two out values.
    if unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native)) }.is_err() {
        return true;
    }
    let ours = if cfg!(target_arch = "aarch64") {
        IMAGE_FILE_MACHINE_ARM64
    } else {
        IMAGE_FILE_MACHINE_AMD64
    };
    native == ours
}

// ---------------------------------------------------------------------------
// Certificate trust (LocalMachine\TrustedPeople)
// ---------------------------------------------------------------------------

struct Store(HCERTSTORE);

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: opened by CertOpenStore.
        unsafe {
            let _ = CertCloseStore(Some(self.0), 0);
        }
    }
}

fn trusted_people(flags: CERT_OPEN_STORE_FLAGS) -> Result<Store, String> {
    // SAFETY: the store name is a static wide string.
    unsafe {
        CertOpenStore(
            CERT_STORE_PROV_SYSTEM_W,
            Default::default(),
            None,
            CERT_OPEN_STORE_FLAGS(CERT_SYSTEM_STORE_LOCAL_MACHINE) | flags,
            Some(w!("TrustedPeople").as_ptr().cast()),
        )
    }
    .map(Store)
    .map_err(|e| format!("Zertifikatspeicher: {}", e.message()))
}

/// Whether the machine already trusts the certificate (`der` encoded). Reading
/// the machine store needs no admin rights.
pub fn certificate_trusted(der: &[u8]) -> Result<bool, String> {
    let store = trusted_people(CERT_STORE_READONLY_FLAG | CERT_STORE_OPEN_EXISTING_FLAG)?;
    // SAFETY: contexts are freed below; `der` outlives the calls.
    unsafe {
        let cert = CertCreateCertificateContext(X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, der);
        if cert.is_null() {
            return Err(emberwick_core::tr!(
                "Zertifikat ist ungültig",
                "The certificate is invalid"
            )
            .into());
        }
        let found = CertFindCertificateInStore(
            store.0,
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            0,
            CERT_FIND_EXISTING,
            Some(cert as *const _),
            None,
        );
        let trusted = !found.is_null();
        if trusted {
            let _ = CertFreeCertificateContext(Some(found));
        }
        let _ = CertFreeCertificateContext(Some(cert));
        Ok(trusted)
    }
}

/// Adds the certificate to `LocalMachine\TrustedPeople`. Needs admin rights.
pub fn trust_certificate(der: &[u8]) -> Result<(), String> {
    let store = trusted_people(CERT_OPEN_STORE_FLAGS(0))?;
    // SAFETY: valid store and buffer.
    unsafe {
        CertAddEncodedCertificateToStore(
            Some(store.0),
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            der,
            CERT_STORE_ADD_USE_EXISTING,
            None,
        )
    }
    .map_err(|e| {
        emberwick_core::tr!(
            "Zertifikat nicht eingetragen: {e}",
            "Certificate not added: {e}",
            e = e.message()
        )
    })
}

// ---------------------------------------------------------------------------
// Copilot key and hotkeys
// ---------------------------------------------------------------------------

const BRANDED_KEY: &str = r"Software\Microsoft\Windows\Shell\BrandedKey";

/// Whether the Copilot key already opens the app with this AUMID. Microsoft
/// documents these values for reading; the choice itself belongs to the user
/// in Settings.
pub fn copilot_key_opens(aumid: &str) -> bool {
    let kind = reg_string(BRANDED_KEY, "BrandedKeyChoiceType");
    let app = reg_string(BRANDED_KEY, "AppAumid");
    kind.as_deref() == Some("App") && app.is_some_and(|a| a.eq_ignore_ascii_case(aumid))
}

/// The setting „Copilot-Taste auf der Tastatur anpassen“ itself. A link to the
/// setting, not to a page: Windows 11 moved it from Personalization › Text input to
/// Bluetooth & devices › Keyboard, and SystemSettings.dll resolves this link to
/// wherever the setting lives (`SystemSettings_Personalize_TextInput_CopilotHardwareKeyboardChoice`).
pub const COPILOT_SETTINGS_URI: &str = "ms-settings:personalization-textinput-copilot-hardwarekey";

/// Whether no other program holds `chord` right now: registers and releases it.
pub fn hotkey_is_free(chord: &Chord) -> bool {
    const PROBE_ID: i32 = 0x7AB1;
    let mods = HOT_KEY_MODIFIERS(chord.modifiers) | MOD_NOREPEAT;
    // SAFETY: a thread hotkey, released right away.
    unsafe {
        match RegisterHotKey(None, PROBE_ID, mods, chord.vk) {
            Ok(()) => {
                let _ = UnregisterHotKey(None, PROBE_ID);
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::{FOLDERID_Programs, FOLDERID_UserProgramFiles};

    #[test]
    fn known_folders_resolve() {
        let programs = known_folder(&FOLDERID_UserProgramFiles).unwrap();
        assert!(programs.ends_with("Programs"), "{programs:?}");
        assert!(known_folder(&FOLDERID_Programs).unwrap().is_absolute());
    }

    #[test]
    fn inside_checks_whole_folder_names() {
        let dir = Path::new(r"C:\Users\u\AppData\Local\Programs\Emberwick");
        assert!(is_inside(
            Path::new(r"c:\users\u\appdata\local\programs\emberwick\emberwick.exe"),
            dir
        ));
        assert!(is_inside(dir, dir));
        assert!(!is_inside(
            Path::new(r"C:\Users\u\AppData\Local\Programs\Emberwick2\emberwick.exe"),
            dir
        ));
    }

    #[test]
    fn own_process_is_not_listed_and_others_are_found() {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        assert!(
            processes_in(dir)
                .iter()
                .all(|p| p.pid != std::process::id())
        );
        // The path of a running process (this one) resolves.
        assert!(image_path(std::process::id()).is_some_and(|p| p == exe));
    }

    #[test]
    fn registry_round_trip_in_a_test_key() {
        let key = r"Software\Emberwick.SetupTest";
        set_reg_string(key, "Text", "äöü \"x\"").unwrap();
        set_reg_dword(key, "Zahl", 7).unwrap();
        assert_eq!(reg_string(key, "Text").as_deref(), Some("äöü \"x\""));
        assert_eq!(reg_dword(key, "Zahl"), Some(7));
        delete_reg_value(key, "Zahl").unwrap();
        delete_reg_value(key, "Zahl").unwrap();
        assert_eq!(reg_dword(key, "Zahl"), None);
        delete_reg_key(key).unwrap();
        assert_eq!(reg_string(key, "Text"), None);
        delete_reg_key(key).unwrap();
    }

    #[test]
    fn shortcut_is_written() {
        let dir = emberwick_core::files::TestDir::new("setup-lnk");
        let link = dir.join("Startmenü").join("Test.lnk");
        create_shortcut(&link, &std::env::current_exe().unwrap(), "Test").unwrap();
        assert!(emberwick_core::files::metadata(&link).unwrap().size > 0);
    }

    #[test]
    fn hotkey_probe_does_not_keep_the_hotkey() {
        // Win+Alt+F24 is used by nobody; probing twice must succeed twice.
        let chord = Chord {
            modifiers: emberwick_core::hotkey::MOD_WIN | emberwick_core::hotkey::MOD_ALT,
            vk: 0x87,
        };
        assert!(hotkey_is_free(&chord));
        assert!(hotkey_is_free(&chord));
    }

    /// Takes ~6 s because the delete waits for the process to end; run with `--ignored`.
    #[test]
    #[ignore]
    fn folder_is_deleted_after_a_delay() {
        use emberwick_core::files;
        let tmp = files::TestDir::new("setup-after-exit");
        let dir = tmp.join("Programm Ordner");
        files::create_dirs(&dir).unwrap();
        let exe = dir.join("uninstall.exe");
        files::write(&exe, "x").unwrap();
        delete_after_exit(&dir, &exe).unwrap();
        assert!(files::exists(&dir).unwrap());
        std::thread::sleep(Duration::from_secs(6));
        assert!(!files::exists(&dir).unwrap(), "{dir:?}");
        // Anything else in the folder keeps it.
        files::create_dirs(&dir).unwrap();
        files::write(&exe, "x").unwrap();
        files::write(dir.join("other.txt"), "x").unwrap();
        delete_after_exit(&dir, &exe).unwrap();
        std::thread::sleep(Duration::from_secs(6));
        assert!(files::exists(dir.join("other.txt")).unwrap());
    }
}
