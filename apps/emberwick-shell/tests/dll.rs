//! The built DLL as Explorer meets it: loaded by path, the class factory found through
//! its export, the command asked for its title and state, and unloaded again. Prints
//! how long each step took (`cargo test -p emberwick-shell --test dll -- --nocapture`).
//! Never invokes the command: that would start a launcher.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::time::Instant;

use windows::Win32::Foundation::{FreeLibrary, S_OK};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, IBindCtx, IClassFactory,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::{
    ECS_ENABLED, IExplorerCommand, IShellItem, IShellItemArray, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromShellItem,
};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, s};

use emberwick_core::files::{self, Op, TestDir};

type GetClassObject =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
type CanUnloadNow = unsafe extern "system" fn() -> HRESULT;

/// The DLL cargo built with this test: next to it in the flat `deps` layout, or in
/// the newest `build\emberwick-shell\<hash>\out` of the build-dir layout.
fn dll() -> PathBuf {
    files::init_for_tests();
    let name = emberwick_core::app::SHELL_DLL_NAME;
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    let flat = dir.join(name);
    if files::is_file(&flat) {
        return flat;
    }
    let package = dir.parent().and_then(Path::parent).unwrap();
    files::list_dir(package)
        .unwrap()
        .into_iter()
        .map(|e| e.path.join("out").join(name))
        .filter_map(|p| Some((files::metadata(&p).ok()?.modified?, p)))
        .max()
        .map(|(_, p)| p)
        .unwrap_or_else(|| panic!("{name} not built below {}", package.display()))
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[test]
fn explorer_loads_asks_and_unloads_the_dll() {
    let dir = TestDir::new("shell-dll");
    let folder = dir.join("Ordner");
    files::create_dirs(&folder).unwrap();
    let path = dll();
    let _grant = files::grant_read(&path).unwrap();
    // The loader opens the DLL itself.
    files::check(Op::Read, &path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    files::check(Op::Read, &folder).unwrap();

    // SAFETY: plain calls; the DLL's exports have the signatures COM defines, and
    // every object is released before the DLL is unloaded.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let item: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(folder.as_os_str()), None::<&IBindCtx>)
                .unwrap();
        let selection: IShellItemArray = SHCreateShellItemArrayFromShellItem(&item).unwrap();

        let t = Instant::now();
        let module = LoadLibraryW(&HSTRING::from(path.as_os_str())).unwrap();
        let load = ms(t);
        let get: GetClassObject =
            std::mem::transmute(GetProcAddress(module, s!("DllGetClassObject")).unwrap());
        let can_unload: CanUnloadNow =
            std::mem::transmute(GetProcAddress(module, s!("DllCanUnloadNow")).unwrap());

        let t = Instant::now();
        let clsid = GUID::from_u128(emberwick_core::app::EXPLORER_COMMAND_CLSID);
        let mut p = null_mut();
        assert_eq!(get(&clsid, &IClassFactory::IID, &mut p), S_OK);
        let factory = IClassFactory::from_raw(p);
        let command: IExplorerCommand = factory.CreateInstance(None::<&IUnknown>).unwrap();
        let create = ms(t);

        let t = Instant::now();
        let title = command.GetTitle(&selection).unwrap();
        let title_ms = ms(t);
        let shown = title.to_string().unwrap();
        CoTaskMemFree(Some(title.0 as *const c_void));
        assert!(shown.contains(emberwick_core::app::DISPLAY_NAME), "{shown}");

        let t = Instant::now();
        let state = command.GetState(&selection, false).unwrap();
        let state_ms = ms(t);
        assert_eq!(state, ECS_ENABLED.0 as u32);

        let t = Instant::now();
        let title = command.GetTitle(&selection).unwrap();
        let again_ms = ms(t);
        CoTaskMemFree(Some(title.0 as *const c_void));

        assert_eq!(can_unload(), windows::Win32::Foundation::S_FALSE);
        drop(command);
        drop(factory);
        assert_eq!(can_unload(), S_OK);
        FreeLibrary(module).unwrap();
        println!(
            "LoadLibrary {load:.2} ms, Klassenfabrik und Objekt {create:.2} ms, erster Titel (liest die Einstellungen) {title_ms:.2} ms, Zustand {state_ms:.2} ms, zweiter Titel {again_ms:.3} ms"
        );
    }
}
