//! Explorer's side played by fakes: an item array for the selection, a site with a
//! folder view for the background of an open folder. Nothing is registered and no
//! launcher starts (`launch` records what it would start).

use std::ptr::null_mut;
use std::sync::{MutexGuard, mpsc};
use std::time::Duration;

use windows::Win32::Foundation::{E_NOINTERFACE, HLOCAL, LocalFree, POINT, PROPERTYKEY};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IAgileObject, IServiceProvider,
    IServiceProvider_Impl,
};
use windows::Win32::System::SystemServices::SFGAO_FLAGS;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::GETPROPERTYSTOREFLAGS;
use windows::Win32::UI::Shell::{
    _SVGIO, CommandLineToArgvW, IEnumShellItems, IFolderView_Impl, IShellItemArray_Impl,
    SHCreateItemFromParsingName, SIATTRIBFLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
use windows::core::AgileReference;

use emberwick_core::files::{self, Op, TestDir};

use super::*;

/// Object counts are process-wide: tests that create objects take turns.
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    // SAFETY: plain call; a second initialisation on the same thread is harmless.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn factory() -> IClassFactory {
    let mut p = null_mut();
    // SAFETY: valid GUIDs and out pointer.
    let hr = unsafe { DllGetClassObject(&CLSID, &IClassFactory::IID, &mut p) };
    assert_eq!(hr, S_OK);
    // SAFETY: DllGetClassObject returned an owned IClassFactory.
    unsafe { IClassFactory::from_raw(p) }
}

fn command() -> IExplorerCommand {
    // SAFETY: plain COM call.
    unsafe { factory().CreateInstance::<_, IExplorerCommand>(None::<&IUnknown>) }.unwrap()
}

fn item(path: &str) -> IShellItem {
    // SAFETY: plain call with a valid string.
    unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(path), None::<&IBindCtx>)
    }
    .unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A shell item for a file or folder of a test; the shell reads its attributes itself.
fn file_item(path: &Path) -> IShellItem {
    files::check(Op::Read, path).unwrap();
    item(&path.to_string_lossy())
}

#[implement(IShellItemArray)]
struct Items(Vec<IShellItem>);

// SAFETY: only used on the test thread that created it.
unsafe impl Send for Items {}
// SAFETY: as above.
unsafe impl Sync for Items {}

impl IShellItemArray_Impl for Items_Impl {
    fn BindToHandler(
        &self,
        _: Ref<IBindCtx>,
        _: *const GUID,
        _: *const GUID,
        _: *mut *mut c_void,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetPropertyStore(
        &self,
        _: GETPROPERTYSTOREFLAGS,
        _: *const GUID,
        _: *mut *mut c_void,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetPropertyDescriptionList(
        &self,
        _: *const PROPERTYKEY,
        _: *const GUID,
        _: *mut *mut c_void,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetAttributes(&self, _: SIATTRIBFLAGS, _: SFGAO_FLAGS) -> Result<SFGAO_FLAGS> {
        Err(E_NOTIMPL.into())
    }
    fn GetCount(&self) -> Result<u32> {
        Ok(self.0.len() as u32)
    }
    fn GetItemAt(&self, i: u32) -> Result<IShellItem> {
        self.0
            .get(i as usize)
            .cloned()
            .ok_or_else(|| E_INVALIDARG.into())
    }
    fn EnumItems(&self) -> Result<IEnumShellItems> {
        Err(E_NOTIMPL.into())
    }
}

fn items(list: Vec<IShellItem>) -> IShellItemArray {
    Items(list).into()
}

/// Explorer's view of an open folder, as the site of the menu offers it. Like the
/// real view it lives in one thread (Explorer's UI thread): another apartment
/// reaches it only through a proxy, and only while that thread pumps messages.
#[implement(IServiceProvider, Agile = false)]
struct ViewSite(IShellItem);

#[implement(IFolderView)]
struct View(IShellItem);

// SAFETY: only used on the test thread that created them.
unsafe impl Send for ViewSite {}
// SAFETY: as above.
unsafe impl Sync for ViewSite {}
// SAFETY: as above.
unsafe impl Send for View {}
// SAFETY: as above.
unsafe impl Sync for View {}

impl IServiceProvider_Impl for ViewSite_Impl {
    fn QueryService(
        &self,
        service: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> Result<()> {
        // SAFETY: COM passes valid pointers.
        if unsafe { *service } != IFolderView::IID {
            return Err(E_NOINTERFACE.into());
        }
        let view: IFolderView = View(self.0.clone()).into();
        // SAFETY: as above.
        unsafe { view.query(riid, ppv) }.ok()
    }
}

impl IFolderView_Impl for View_Impl {
    fn GetCurrentViewMode(&self) -> Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn SetCurrentViewMode(&self, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetFolder(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        // SAFETY: COM passes valid pointers.
        unsafe { self.0.query(riid, ppv) }.ok()
    }
    fn Item(&self, _: i32) -> Result<*mut ITEMIDLIST> {
        Err(E_NOTIMPL.into())
    }
    fn ItemCount(&self, _: &_SVGIO) -> Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn Items(&self, _: &_SVGIO, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetSelectionMarkedItem(&self) -> Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn GetFocusedItem(&self) -> Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemPosition(&self, _: *const ITEMIDLIST) -> Result<POINT> {
        Err(E_NOTIMPL.into())
    }
    fn GetSpacing(&self, _: *mut POINT) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetDefaultSpacing(&self) -> Result<POINT> {
        Err(E_NOTIMPL.into())
    }
    fn GetAutoArrange(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SelectItem(&self, _: i32, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SelectAndPositionItems(
        &self,
        _: u32,
        _: *const *const ITEMIDLIST,
        _: *const POINT,
        _: u32,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

/// Handles what is waiting for this thread, as an STA does when it pumps messages.
fn pump() {
    let mut msg = MSG::default();
    // SAFETY: plain message loop on the calling thread.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

fn co_text(s: Result<PWSTR>) -> String {
    let s = s.unwrap();
    // SAFETY: a string from the command, freed once.
    unsafe {
        let text = s.to_string().unwrap();
        CoTaskMemFree(Some(s.0 as *const c_void));
        text
    }
}

fn state(c: &IExplorerCommand, items: Option<&IShellItemArray>) -> u32 {
    // SAFETY: plain COM call.
    unsafe { c.GetState(items, false) }.unwrap()
}

fn taken() -> Vec<Launch> {
    LAUNCHED.with(|v| std::mem::take(&mut *v.borrow_mut()))
}

/// Splits a command line like the launcher's C runtime does.
fn argv(line: &str) -> Vec<String> {
    let mut n = 0;
    // SAFETY: the array is freed once with LocalFree; `n` entries are valid.
    unsafe {
        let list = CommandLineToArgvW(&HSTRING::from(line), &mut n);
        assert!(!list.is_null());
        let out = (0..n as usize)
            .map(|i| (*list.add(i)).to_string().unwrap())
            .collect();
        LocalFree(Some(HLOCAL(list.cast())));
        out
    }
}

fn same(a: &Path, b: &Path) -> bool {
    files::long_path(a)
        .as_os_str()
        .eq_ignore_ascii_case(files::long_path(b).as_os_str())
}

#[test]
fn other_classes_and_aggregation_are_refused() {
    let _s = serial();
    let other = GUID::from_u128(0x1234);
    let mut p = null_mut();
    // SAFETY: valid pointers.
    unsafe {
        assert_eq!(
            DllGetClassObject(&other, &IClassFactory::IID, &mut p),
            CLASS_E_CLASSNOTAVAILABLE
        );
        assert!(p.is_null());
        assert_eq!(
            DllGetClassObject(&CLSID, &IClassFactory::IID, null_mut()),
            E_POINTER
        );
        assert_eq!(
            DllGetClassObject(&CLSID, &IExplorerCommand::IID, &mut p),
            E_NOINTERFACE
        );
    }
    let outer: IUnknown = command().cast().unwrap();
    // SAFETY: plain COM call.
    let e = unsafe { factory().CreateInstance::<_, IExplorerCommand>(&outer) }.unwrap_err();
    assert_eq!(e.code(), CLASS_E_NOAGGREGATION);
}

#[test]
fn title_icon_and_fixed_answers() {
    let _s = serial();
    assert_eq!(title(Lang::De), "Mit Emberwick durchsuchen");
    assert_eq!(title(Lang::En), "Search with Emberwick");
    let c = command();
    // SAFETY: plain COM calls; the strings are freed once.
    unsafe {
        let t = c.GetTitle(None).unwrap();
        let shown = t.to_string().unwrap();
        CoTaskMemFree(Some(t.0 as *const c_void));
        assert!(Lang::ALL.iter().any(|&l| title(l) == shown), "{shown}");

        let i = c.GetIcon(None).unwrap();
        let icon_text = i.to_string().unwrap();
        CoTaskMemFree(Some(i.0 as *const c_void));
        assert_eq!(icon_text, icon(&own_dir().unwrap()));
        assert!(icon_text.ends_with(r"\emberwick.exe,-1"), "{icon_text}");

        assert_eq!(c.GetCanonicalName().unwrap(), CLSID);
        assert_eq!(c.GetFlags().unwrap(), ECF_DEFAULT.0 as u32);
        assert_eq!(c.GetToolTip(None).unwrap_err().code(), E_NOTIMPL);
        assert_eq!(c.EnumSubCommands().unwrap_err().code(), E_NOTIMPL);
    }
}

#[test]
fn one_folder_is_offered_and_opens_the_launcher_there() {
    let _s = serial();
    let dir = TestDir::new("shell-folder");
    let folder = dir.join("Notizen für Jörg & Co");
    files::create_dirs(&folder).unwrap();
    let c = command();
    let one = items(vec![file_item(&folder)]);
    assert_eq!(state(&c, Some(&one)), ECS_ENABLED.0 as u32);
    assert!(taken().is_empty(), "GetState starts nothing");

    // SAFETY: plain COM call.
    unsafe { c.Invoke(&one, None::<&IBindCtx>) }.unwrap();
    let launched = taken();
    assert_eq!(launched.len(), 1);
    let l = &launched[0];
    let own = own_dir().unwrap();
    assert_eq!(l.exe, own.join("emberwick.exe"));
    assert_eq!(l.current_dir, own);
    let args = argv(&l.command_line);
    assert_eq!(args[0], l.exe.to_string_lossy());
    assert_eq!(&args[1..5], ["--launcher", "--via", "explorer", "--folder"]);
    assert!(
        same(Path::new(&args[5]), &folder),
        "{} vs {}",
        args[5],
        folder.display()
    );
    assert_eq!(args.len(), 6);
}

#[test]
fn several_items_files_and_places_off_disk_hide_it() {
    let _s = serial();
    let dir = TestDir::new("shell-hidden");
    let (a, b) = (dir.join("a"), dir.join("b"));
    files::create_dirs(&a).unwrap();
    files::create_dirs(&b).unwrap();
    let note = dir.join("Notiz.md");
    files::write(&note, b"# Notiz").unwrap();
    // An empty zip archive: a folder for Explorer, but a stream too.
    let zip = dir.join("Archiv.zip");
    let mut empty_zip = b"PK\x05\x06".to_vec();
    empty_zip.extend([0u8; 18]);
    files::write(&zip, &empty_zip).unwrap();
    let this_pc = item("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");

    let c = command();
    for (what, list) in [
        ("two folders", vec![file_item(&a), file_item(&b)]),
        ("a file", vec![file_item(&note)]),
        ("a zip folder", vec![file_item(&zip)]),
        ("This PC", vec![this_pc]),
    ] {
        let arr = items(list);
        assert_eq!(state(&c, Some(&arr)), ECS_HIDDEN.0 as u32, "{what}");
        // SAFETY: plain COM call.
        let e = unsafe { c.Invoke(&arr, None::<&IBindCtx>) }.unwrap_err();
        assert_eq!(e.code(), E_INVALIDARG, "{what}");
    }
    assert!(taken().is_empty());
}

/// Only the launcher, without `--folder`.
fn searches_everywhere(l: &Launch) -> bool {
    argv(&l.command_line)[1..] == ["--launcher", "--via", "explorer"]
}

#[test]
fn the_background_of_an_open_folder_comes_from_the_site() {
    let _s = serial();
    let dir = TestDir::new("shell-background");
    let folder = dir.join("Projekte 2026");
    files::create_dirs(&folder).unwrap();
    let c = command();
    let with_site: IObjectWithSite = c.cast().unwrap();
    let site: IServiceProvider = ViewSite(file_item(&folder)).into();
    // SAFETY: plain COM calls.
    unsafe {
        with_site.SetSite(&site).unwrap();
        let back: IServiceProvider = with_site.GetSite().unwrap();
        assert_eq!(
            back.cast::<IUnknown>().unwrap(),
            site.cast::<IUnknown>().unwrap()
        );
    }
    assert_eq!(state(&c, None), ECS_ENABLED.0 as u32);
    assert_eq!(state(&c, Some(&items(vec![]))), ECS_ENABLED.0 as u32);
    // SAFETY: plain COM call.
    unsafe { c.Invoke(None::<&IShellItemArray>, None::<&IBindCtx>) }.unwrap();
    let launched = taken();
    assert_eq!(launched.len(), 1);
    let args = argv(&launched[0].command_line);
    assert!(same(Path::new(&args[5]), &folder), "{}", args[5]);

    // A selection wins over the background.
    let other = dir.join("Anderer");
    files::create_dirs(&other).unwrap();
    // SAFETY: plain COM call.
    unsafe { c.Invoke(&items(vec![file_item(&other)]), None::<&IBindCtx>) }.unwrap();
    assert!(same(Path::new(&argv(&taken()[0].command_line)[5]), &other));

    // Without a site the background is still offered (the state never asks the
    // site); the launcher then searches everywhere.
    // SAFETY: plain COM calls.
    unsafe {
        with_site.SetSite(None::<&IUnknown>).unwrap();
        assert_eq!(
            with_site.GetSite::<IServiceProvider>().unwrap_err().code(),
            E_FAIL
        );
    }
    assert_eq!(state(&c, None), ECS_ENABLED.0 as u32);
    // SAFETY: plain COM call.
    unsafe { c.Invoke(None::<&IShellItemArray>, None::<&IBindCtx>) }.unwrap();
    assert!(searches_everywhere(&taken()[0]));
}

/// A view that shows no folder on disk: the state cannot tell (it does not ask the
/// view), so the click opens the launcher for everything instead of doing nothing.
#[test]
fn a_background_off_disk_opens_the_launcher_everywhere() {
    let _s = serial();
    let c = command();
    let with_site: IObjectWithSite = c.cast().unwrap();
    let this_pc: IServiceProvider =
        ViewSite(item("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}")).into();
    // SAFETY: plain COM calls.
    unsafe {
        with_site.SetSite(&this_pc).unwrap();
        c.Invoke(&items(vec![]), None::<&IBindCtx>).unwrap();
    }
    let launched = taken();
    assert_eq!(launched.len(), 1);
    assert!(searches_everywhere(&launched[0]), "{}", launched[0].command_line);
    assert_eq!(launched[0].exe, own_dir().unwrap().join("emberwick.exe"));
}

/// windows-rs makes objects agile unless told otherwise (`IAgileObject` and the
/// free-threaded marshaler); COM would then hand other threads the object itself
/// instead of a proxy into its apartment.
#[test]
fn the_command_stays_in_its_apartment() {
    let _s = serial();
    let c = command();
    assert!(c.cast::<IAgileObject>().is_err());
}

/// Explorer asks for title, icon and state while its UI thread, where the view and so
/// the site live, waits for the answers without pumping messages. Nothing on that path
/// may need the UI thread: a call through the site would wait for it, and Explorer
/// would hang until it gave up on the handler.
#[test]
fn the_menu_never_waits_for_explorers_blocked_ui_thread() {
    // This thread plays Explorer's UI thread.
    let _s = serial();
    let dir = TestDir::new("shell-blocked-ui");
    let (open, selected) = (dir.join("Offen"), dir.join("Markiert"));
    files::create_dirs(&open).unwrap();
    files::create_dirs(&selected).unwrap();
    let site: IServiceProvider = ViewSite(file_item(&open)).into();
    let site = AgileReference::new(&site).unwrap();

    let (answers, answered) = mpsc::channel();
    // The handler's own apartment: the COM surrogate's thread, or one of Explorer's.
    let handler = std::thread::spawn(move || {
        // SAFETY: once on this thread, undone at the end.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
        {
            let agile = site;
            let c = command();
            let with_site: IObjectWithSite = c.cast().unwrap();
            // A proxy: calls through it run in the UI thread.
            let site = agile.resolve().unwrap();
            // SAFETY: plain COM calls.
            unsafe { with_site.SetSite(&site) }.unwrap();
            // SAFETY: as above.
            let shown = co_text(unsafe { c.GetTitle(None) });
            // SAFETY: as above.
            let icon = co_text(unsafe { c.GetIcon(None) });
            let background = state(&c, None);
            let empty = state(&c, Some(&items(vec![])));
            let one = state(&c, Some(&items(vec![file_item(&selected)])));
            let _ = answers.send((shown, icon, background, empty, one));
        }
        // SAFETY: every COM object of this thread is released above.
        unsafe { CoUninitialize() };
    });

    // Explorer's wait: no messages are pumped meanwhile.
    let got = answered.recv_timeout(Duration::from_secs(5));
    // Then let a stuck call and the release of the site through, so the thread ends.
    while !handler.is_finished() {
        pump();
        std::thread::sleep(Duration::from_millis(1));
    }
    handler.join().unwrap();
    let (shown, icon, background, empty, one) =
        got.expect("the menu waited for Explorer's blocked UI thread");
    assert!(Lang::ALL.iter().any(|&l| title(l) == shown), "{shown}");
    assert!(icon.ends_with(r"\emberwick.exe,-1"), "{icon}");
    assert_eq!(background, ECS_ENABLED.0 as u32, "background");
    assert_eq!(empty, ECS_ENABLED.0 as u32, "empty selection");
    assert_eq!(one, ECS_ENABLED.0 as u32, "one folder");
}

#[test]
fn quoted_paths_survive_the_command_line() {
    for arg in [
        r"C:\",
        r"C:\Program Files\Emberwick",
        r"C:\Users\Jörg\Notizen mit Leerzeichen\",
        r"\\server\freigabe\Ordner",
        r"D:\100% fertig\a&b (Kopie)",
        r#"a"b\"c"#,
        "",
    ] {
        let line = format!("x.exe --folder {}", quote(arg));
        assert_eq!(argv(&line), ["x.exe", "--folder", arg], "{line}");
    }
}

#[test]
fn a_panic_becomes_an_error() {
    let r: Result<()> = guard(|| panic!("test panic inside a COM method"));
    assert_eq!(r.unwrap_err().code(), E_UNEXPECTED);
}

#[test]
fn objects_and_locks_decide_unloading() {
    let _s = serial();
    assert_eq!(DllCanUnloadNow(), S_OK, "a test left an object alive");
    let f = factory();
    assert_eq!(DllCanUnloadNow(), S_FALSE);
    let c = command();
    drop(f);
    assert_eq!(DllCanUnloadNow(), S_FALSE);
    drop(c);
    assert_eq!(DllCanUnloadNow(), S_OK);
    let f = factory();
    // SAFETY: plain COM calls.
    unsafe {
        f.LockServer(true).unwrap();
        drop(f);
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        let f = factory();
        f.LockServer(false).unwrap();
        f.LockServer(false).unwrap();
        drop(f);
    }
    assert_eq!(DllCanUnloadNow(), S_OK);
}
