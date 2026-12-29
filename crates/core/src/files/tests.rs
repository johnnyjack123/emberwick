//! The policy holds: every role stays inside its roots, with the permissions it was
//! given, whatever path it is handed. Everything happens in temporary folders.

use super::*;

/// A layout below a fresh test folder, with the folders a real installation has.
fn layout(dir: &TestDir) -> Layout {
    let l = Layout::below(dir.path());
    create_owned(&l.config_dir).unwrap();
    create_owned(&l.models_dir.join("ocr")).unwrap();
    write_user_file(l.models_dir.join("ocr").join("det.onnx"), b"model").unwrap();
    write_user_file(l.config_dir.join("config.toml"), b"[ui]\n").unwrap();
    l
}

fn code<T: fmt::Debug>(r: std::result::Result<T, fsguard::Error>) -> Code {
    r.expect_err("must be refused").code()
}

#[test]
fn every_role_gets_only_its_folders() {
    let dir = TestDir::new("policy");
    let l = layout(&dir);
    let names = |role: Role| -> Vec<&'static str> {
        let mut n: Vec<_> = policy(&role, &l).iter().map(|s| s.name).collect();
        n.sort_unstable();
        n
    };
    assert_eq!(names(Role::Daemon), ["config", "logs"]);
    assert_eq!(names(Role::Launcher), ["config", "launcher-cache", "logs"]);
    assert_eq!(
        names(Role::Circle),
        ["config", "handoff", "lens", "logs", "models", "onnxruntime"]
    );
    assert_eq!(
        names(Role::Assist),
        [
            "cache",
            "config",
            "handoff",
            "history",
            "logs",
            "models",
            "onnxruntime"
        ]
    );
    assert_eq!(
        names(Role::App),
        ["cache", "config", "data", "history", "logs", "models", "onnxruntime"]
    );
    assert_eq!(
        names(Role::Runtime),
        [
            "config",
            "index",
            "logs",
            "models",
            "modules",
            "onnxruntime"
        ]
    );
    assert_eq!(
        names(Role::Manager),
        ["config", "index", "logs", "models", "modules"]
    );
    assert_eq!(names(Role::ManagerConsent), ["config", "logs"]);
    assert_eq!(names(Role::Rpc), ["config"]);
    assert_eq!(names(Role::Shell), ["config"]);
    assert!(policy(&Role::Shell, &l).iter().all(|s| !s.create));
    assert!(names(Role::Tool).is_empty());
    // Only the app and the runtime manager may write the settings; nobody but they and
    // the setup changes models.
    for role in [
        Role::Daemon,
        Role::Circle,
        Role::Assist,
        Role::Launcher,
        Role::Runtime,
        Role::ManagerConsent,
        Role::Rpc,
        Role::Shell,
    ] {
        for s in policy(&role, &l) {
            if s.name == "config" || s.name == "models" || s.name == "onnxruntime" {
                assert_eq!(s.perms, Perms::READ, "{role:?} {}", s.name);
            }
        }
    }
}

#[test]
fn paths_outside_the_roots_are_refused() {
    let dir = TestDir::new("outside");
    let l = layout(&dir);
    let secret = dir.join("secret.txt");
    write_user_file(&secret, b"secret").unwrap();
    for role in [
        Role::Daemon,
        Role::Circle,
        Role::Assist,
        Role::Launcher,
        Role::App,
        Role::Runtime,
    ] {
        let g = build(&role, &l).unwrap();
        assert_eq!(code(g.read(&secret)), Code::OutsideRoots, "{role:?}");
        assert_eq!(code(g.write(&secret, b"x")), Code::OutsideRoots, "{role:?}");
        assert_eq!(code(g.delete_file(&secret)), Code::OutsideRoots, "{role:?}");
        assert_eq!(
            code(g.read(r"C:\Windows\win.ini")),
            Code::OutsideRoots,
            "{role:?}"
        );
        // `..` out of a root lands outside it.
        let up = l.logs_dir().join("..").join("..").join("secret.txt");
        assert_eq!(code(g.read(&up)), Code::OutsideRoots, "{role:?}");
        assert_eq!(code(g.write(&up, b"x")), Code::OutsideRoots, "{role:?}");
    }
    assert_eq!(read(&secret).unwrap(), b"secret");
}

#[test]
fn a_junction_out_of_a_root_is_refused() {
    let dir = TestDir::new("junction");
    let l = layout(&dir);
    let outside = dir.join("outside");
    create_owned(&outside).unwrap();
    write_user_file(outside.join("secret.txt"), b"secret").unwrap();
    let g = build(&Role::Assist, &l).unwrap();
    let link = l.history_dir().join("escape");
    junction_for_tests(&outside, &link).unwrap();

    let through = link.join("secret.txt");
    assert_eq!(code(g.read(&through)), Code::OutsideRoots);
    assert_eq!(code(g.write(&through, b"x")), Code::OutsideRoots);
    assert_eq!(code(g.delete_file(&through)), Code::OutsideRoots);
    assert_eq!(
        code(g.write(link.join("new.txt"), b"x")),
        Code::OutsideRoots
    );
    // Deleting the history recursively takes the junction, not what it points to.
    let opts = TreeOptions {
        contents_only: true,
        ..TreeOptions::default()
    };
    g.delete_tree_with(l.history_dir(), opts).unwrap();
    assert_eq!(read(outside.join("secret.txt")).unwrap(), b"secret");
}

#[test]
fn read_only_roots_refuse_writes() {
    let dir = TestDir::new("readonly");
    let l = layout(&dir);
    let model = l.models_dir.join("ocr").join("det.onnx");
    let config = l.config_dir.join("config.toml");
    for role in [Role::Circle, Role::Assist, Role::Runtime] {
        let g = build(&role, &l).unwrap();
        assert_eq!(g.read(&model).unwrap(), b"model", "{role:?}");
        assert_eq!(
            code(g.write(&model, b"x")),
            Code::PermissionMissing,
            "{role:?}"
        );
        assert_eq!(
            code(g.delete_file(&model)),
            Code::PermissionMissing,
            "{role:?}"
        );
        let other = l.models_dir.join("ocr").join("other.onnx");
        assert_eq!(
            code(g.rename(&model, &other)),
            Code::PermissionMissing,
            "{role:?}"
        );
        assert_eq!(
            code(g.write(&config, b"x")),
            Code::PermissionMissing,
            "{role:?}"
        );
    }
    let daemon = build(&Role::Daemon, &l).unwrap();
    assert_eq!(code(daemon.write(&config, b"x")), Code::PermissionMissing);
    // Logs are appended to, never read back by the daemon.
    let log = l.logs_dir().join("daemon.log");
    daemon.append(&log, b"line\n").unwrap();
    assert_eq!(code(daemon.read(&log)), Code::PermissionMissing);
    // The circle worker leaves a selection; it cannot read the assistant's history.
    let circle = build(&Role::Circle, &l).unwrap();
    circle
        .write(l.handoff_dir().join("selection.txt"), b"t")
        .unwrap();
    let db = l.history_dir().join("history.db");
    assert_eq!(code(circle.write(&db, b"x")), Code::OutsideRoots);
    assert_eq!(read(&model).unwrap(), b"model");
}

#[test]
fn sensitive_names_are_never_touched() {
    let dir = TestDir::new("deny");
    let l = layout(&dir);
    let g = build(&Role::App, &l).unwrap();
    for name in [".env", ".git", "signing.pfx", "id.key", "cert.pem"] {
        let p = l.history_dir().join(name);
        assert_eq!(code(g.write(&p, b"x")), Code::DeniedByPattern, "{name}");
    }
}

#[test]
fn created_folders_carry_the_marker() {
    let dir = TestDir::new("marker");
    let deep = dir.join("a").join("b").join("c");
    create_dirs(&deep).unwrap();
    for d in [dir.join("a"), dir.join("a").join("b"), deep] {
        check_owned_dir(&d, TreeOptions::default()).unwrap();
        assert_eq!(
            marker_bytes(&d).unwrap(),
            b"fsguard-owned:Emberwick\n",
            "{}",
            d.display()
        );
        // The name is reserved: no operation of the guard names it.
        assert_eq!(
            exists(d.join(MARKER)).unwrap_err().code(),
            Code::DeniedByPattern
        );
    }
    // The marker stays out of listings.
    assert!(
        list_dir(dir.join("a").join("b").join("c"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn removing_an_owned_folder_needs_the_marker_and_no_link() {
    let dir = TestDir::new("remove");
    let owned = dir.join("owned");
    create_dirs(owned.join("sub")).unwrap();
    write(owned.join("sub").join("f.txt"), b"x").unwrap();

    // Not created by us: refused, nothing deleted.
    let foreign = dir.join("foreign");
    with_parent(&foreign, Perms::CREATE | Perms::MODIFY, |g| {
        g.create_dir_with(&foreign, DirOptions::default())?;
        g.write(foreign.join("keep.txt"), b"keep")?;
        Ok(())
    })
    .unwrap();
    let e = remove_owned_dir(&foreign, TreeOptions::default()).unwrap_err();
    assert_eq!(e.code(), Code::MarkerMissing);
    assert_eq!(read(foreign.join("keep.txt")).unwrap(), b"keep");

    // A junction in the folder's place (here to a marked folder): refused, target intact.
    let link = dir.join("link");
    junction_for_tests(&owned, &link).unwrap();
    let e = remove_owned_dir(&link, TreeOptions::default()).unwrap_err();
    assert_eq!(e.code(), Code::LinkInPath);
    assert_eq!(read(owned.join("sub").join("f.txt")).unwrap(), b"x");
    with_parent(&link, Perms::DELETE, |g| Ok(g.delete_file(&link)?)).unwrap();

    // Over the circuit breaker: refused, nothing deleted.
    let small = TreeOptions {
        max_files: Some(1),
        ..TreeOptions::default()
    };
    write(owned.join("g.txt"), b"y").unwrap();
    let e = remove_owned_dir(&owned, small).unwrap_err();
    assert_eq!(e.code(), Code::DeleteLimitExceeded);
    assert!(exists(owned.join("g.txt")).unwrap());

    // Ours: gone; a second time is fine.
    remove_owned_dir(&owned, TreeOptions::default()).unwrap();
    assert!(!exists(&owned).unwrap());
    remove_owned_dir(&owned, TreeOptions::default()).unwrap();
}

#[test]
fn user_files_are_granted_one_at_a_time() {
    let dir = TestDir::new("grant");
    let picked = dir.join("picked.png");
    let other = dir.join("other.png");
    write(&picked, b"png").unwrap();
    write(&other, b"png").unwrap();
    // A guard like the circle worker's, without the test folder as a root.
    let g = Guard::new();
    let grant = g.grant(&picked, Perms::READ).unwrap();
    assert_eq!(g.read(&picked).unwrap(), b"png");
    assert_eq!(code(g.read(&other)), Code::OutsideRoots);
    assert_eq!(code(g.write(&picked, b"x")), Code::PermissionMissing);
    drop(grant);
    assert_eq!(code(g.read(&picked)), Code::OutsideRoots);
}

#[test]
fn names_from_outside_stay_below_their_folder() {
    let base = Path::new(r"C:\data\models");
    assert_eq!(
        safe_join(base, "ocr/det.onnx").unwrap(),
        base.join("ocr").join("det.onnx")
    );
    for bad in [
        r"..\config.toml",
        "../x",
        r"C:\Windows\x",
        r"\\server\x",
        "a:stream",
        "CON",
        "x. ",
    ] {
        let e = safe_join(base, bad).unwrap_err();
        assert!(e.code() != Code::Allowed, "{bad}");
    }
}

#[test]
fn errors_speak_both_languages_and_map_to_io() {
    let e = FileError::new(Code::OutsideRoots, r"C:\x");
    for lang in [crate::i18n::Lang::De, crate::i18n::Lang::En] {
        let _l = crate::i18n::scoped(lang);
        let text = e.to_string();
        assert!(
            text.contains(DISPLAY_NAME) && text.contains("outside-roots"),
            "{text}"
        );
    }
    let io: io::Error = FileError::new(Code::PermissionMissing, "x").into();
    assert_eq!(io.kind(), io::ErrorKind::PermissionDenied);
    let io: io::Error = FileError::new(Code::NotFound, "x").into();
    assert_eq!(io.kind(), io::ErrorKind::NotFound);
}

#[test]
fn the_setup_creates_folders_only_while_installing() {
    let dir = TestDir::new("policy-setup");
    let setup = |installing: bool, models_read_only: bool| SetupPaths {
        install_dir: dir.join("Programs").join("Emberwick"),
        start_menu_link: dir.join("Startmenü").join("Emberwick.lnk"),
        runtime_menu_link: dir.join("Startmenü").join("Emberwick Runtime.lnk"),
        config_dir: dir.join("config"),
        config_source: dir.join("config").join("config.toml"),
        data_dir: dir.join("data"),
        models_dir: dir.join("data").join("models"),
        models_read_only,
        logs_dir: dir.join("data").join("logs"),
        scratch: dir.join("scratch"),
        own_exe: std::env::current_exe().unwrap(),
        installing,
    };
    let l = Layout::below(dir.path());

    // Uninstalling creates nothing: a missing folder stays missing (and unregistered).
    let s = setup(false, false);
    let g = build(&Role::Setup(Box::new(s.clone())), &l).unwrap();
    for p in [&s.install_dir, &s.config_dir, &s.scratch, &s.models_dir] {
        assert!(probe(p).is_none(), "{}", p.display());
    }
    assert_eq!(
        code(g.write(s.install_dir.join("x.exe"), b"x")),
        Code::OutsideRoots
    );

    // Installing creates the program, settings and models folders with markers, but
    // not the scratch folder, which only a package registration needs.
    let s = setup(true, false);
    let g = build(&Role::Setup(Box::new(s.clone())), &l).unwrap();
    for p in [&s.install_dir, &s.config_dir, &s.models_dir] {
        check_owned_dir(p, TreeOptions::default()).unwrap();
    }
    // Old markers are upgraded only in the setup's own folders, never in a models folder
    // outside them (a dry run's is the real one).
    assert_eq!(
        own_dirs(&Role::Setup(Box::new(s.clone())), &l),
        [
            s.install_dir.clone(),
            s.config_dir.clone(),
            s.data_dir.clone()
        ]
    );
    assert!(probe(&s.scratch).is_none());
    g.write(s.install_dir.join("emberwick.exe"), b"x").unwrap();
    // The data folder itself is never a root of the setup: only `remove_owned_dir`
    // deletes it, with its own checks.
    assert_eq!(
        code(g.write(s.data_dir.join("x.txt"), b"x")),
        Code::OutsideRoots
    );
    assert_eq!(
        code(g.delete_file(s.own_exe.clone())),
        Code::PermissionMissing
    );

    // A models folder given for a dry run is only read.
    let s = setup(true, true);
    let g = build(&Role::Setup(Box::new(s.clone())), &l).unwrap();
    assert_eq!(
        code(g.write(s.models_dir.join("ocr.onnx"), b"x")),
        Code::PermissionMissing
    );
}

#[test]
fn the_runtime_manager_gets_only_what_it_needs() {
    let dir = TestDir::new("manager");
    let l = layout(&dir);
    for d in [l.index_dir(), l.modules_dir().join("embed"), l.history_dir()] {
        create_owned(&d).unwrap();
    }
    let index_file = l.index_dir().join("folders.json");
    write_user_file(&index_file, b"{}").unwrap();
    let g = build(&Role::Manager, &l).unwrap();

    // The settings: changed in place, nothing new next to them.
    let config = l.config_dir.join("config.toml");
    assert_eq!(g.read(&config).unwrap(), b"[ui]\n");
    g.write(&config, b"[runtime.embed]\nmodel = \"e5\"\n").unwrap();
    assert_eq!(
        code(g.write(l.config_dir.join("other.toml"), b"x")),
        Code::PermissionMissing
    );
    assert_eq!(code(g.delete_file(&config)), Code::PermissionMissing);

    // Models: downloaded through `.part`, renamed into place, deleted on uninstall.
    let part = l.models_dir.join("ocr").join("rec.onnx.part");
    g.write(&part, b"model").unwrap();
    let rec = l.models_dir.join("ocr").join("rec.onnx");
    g.rename_with(&part, &rec, MoveOptions { overwrite: false })
        .unwrap();
    g.delete_file(&rec).unwrap();

    // Data folders of modules: deleted, never read or written.
    assert_eq!(code(g.read(&index_file)), Code::PermissionMissing);
    assert_eq!(
        code(g.write(l.index_dir().join("new.db"), b"x")),
        Code::PermissionMissing
    );
    assert_eq!(code(g.list_dir(l.modules_dir())), Code::PermissionMissing);
    let contents = TreeOptions {
        contents_only: true,
        ..TreeOptions::default()
    };
    g.delete_tree_with(l.index_dir(), contents).unwrap();
    assert!(!exists(&index_file).unwrap());
    g.delete_tree_with(l.modules_dir().join("embed"), TreeOptions::default())
        .unwrap();

    // Nothing of the apps' own data.
    let db = l.history_dir().join("history.db");
    assert_eq!(code(g.write(&db, b"x")), Code::OutsideRoots);
    assert_eq!(code(g.read(l.cache_dir().join("x"))), Code::OutsideRoots);

    // The consent dialog only reads the settings.
    let consent = build(&Role::ManagerConsent, &l).unwrap();
    assert!(consent.read(&config).is_ok());
    assert_eq!(code(consent.write(&config, b"x")), Code::PermissionMissing);
    assert_eq!(code(consent.read(l.models_dir.join("ocr").join("det.onnx"))), Code::OutsideRoots);
    assert_eq!(code(consent.delete_file(&config)), Code::PermissionMissing);
}

#[test]
fn locations_compare_through_links_and_case() {
    let tmp = TestDir::new("same-location");
    let real = tmp.join("Echt");
    create_dirs(&real).unwrap();
    let link = tmp.join("Verweis");
    junction_for_tests(&real, &link).unwrap();
    assert!(same_location(&real, &link));
    let upper = PathBuf::from(real.display().to_string().to_uppercase());
    assert!(same_location(&real, &upper));
    assert!(same_location(&real, real.join("")));
    assert!(!same_location(&real, tmp.path()));
    // Not there: spelled-out names decide, and never equal to one that exists.
    let missing = tmp.join("fehlt");
    assert!(same_location(&missing, tmp.join("FEHLT")));
    assert!(!same_location(&missing, &real));
    with_parent(&link, Perms::DELETE, |g| Ok(g.delete_file(&link)?)).unwrap();
}

#[test]
fn a_drive_root_serves_as_a_named_folder_or_parent() {
    // fsguard 1.0 refuses a drive root as a root unless asked; Explorer can hand one to the
    // launcher, and the user can name a file at the top of a drive. Nothing is written.
    let drive = paths::temp_dir().ancestors().last().unwrap().to_path_buf();
    assert_eq!(probe(&drive), Some(Kind::Dir), "{}", drive.display());
    assert!(resolved(&drive).is_some());
    assert!(same_location(&drive, &drive));
    check_new_file(drive.join("emberwick-test-never-written.txt")).unwrap();
}

#[test]
fn short_names_are_spelled_out() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let tmp = TestDir::new("long-path");
    let dir = tmp.join("a rather long folder name");
    create_dirs(&dir).unwrap();
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated, `buf` is writable.
    let n =
        unsafe { GetShortPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    assert!(n > 0 && n < buf.len());
    let short = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
    // Volumes without 8.3 names give the long name back; the comparison still has to hold.
    let rest = Path::new("not yet").join("x.txt");
    assert_eq!(long_path(&short.join(&rest)), long_path(&dir).join(&rest));
    assert!(long_path(&short).ends_with("a rather long folder name"));
}

#[test]
fn the_launcher_opens_only_what_it_was_granted() {
    let dir = TestDir::new("launcher");
    let l = layout(&dir);
    let g = build(&Role::Launcher, &l).unwrap();
    // Settings: read, never written.
    assert!(g.read(l.config_dir.join("config.toml")).is_ok());
    assert_eq!(
        code(g.write(l.config_dir.join("config.toml"), b"x")),
        Code::PermissionMissing
    );
    // Its cache, without delete; no other data folder: history, models, the index
    // and the assistant's cache stay closed.
    let own = l.cache_dir().join("launcher").join("apps.json");
    g.write(&own, b"[]").unwrap();
    g.write(&own, b"[[\"Rechner\",\"calc\"]]").unwrap();
    assert!(g.read(&own).is_ok());
    assert_eq!(code(g.delete_file(&own)), Code::PermissionMissing);
    for closed in [
        l.cache_dir().join("other.bin"),
        l.history_dir().join("history.db"),
        l.models_dir.join("ocr").join("det.onnx"),
        l.index_dir().join("folders.json"),
    ] {
        assert_eq!(code(g.read(&closed)), Code::OutsideRoots, "{}", closed.display());
    }
    // A note the user picks in the results: readable only while its grant lives.
    let note = dir.join("Tresor").join("Brot.md");
    write_user_file(&note, b"# Brot").unwrap();
    let granted = g.grant(&note, Perms::READ).unwrap();
    assert!(g.check(Op::Read, &note, None).is_ok());
    assert_eq!(code(g.write(&note, b"x")), Code::PermissionMissing);
    assert_eq!(code(g.read(dir.join("Tresor").join("Andere.md"))), Code::OutsideRoots);
    drop(granted);
    assert_eq!(code(g.read(&note)), Code::OutsideRoots);
}

// ---------------------------------------------------------------------------
// Markers of fsguard 0.1.0
// ---------------------------------------------------------------------------

/// Makes the marker of `dir` what fsguard 0.1.0 wrote: an empty file. fsguard refuses the
/// reserved name, so the test writes it directly.
// fsguard: allow(test fixture: fsguard refuses the reserved marker name)
#[allow(clippy::disallowed_methods)]
fn make_old(dir: &Path) {
    std::fs::write(dir.join(MARKER), b"").unwrap(); // fsguard: allow(test fixture)
}

/// The bytes of the marker of `dir`, read directly for the same reason.
// fsguard: allow(test fixture: fsguard refuses the reserved marker name)
#[allow(clippy::disallowed_methods)]
fn marker_bytes(dir: &Path) -> Option<Vec<u8>> {
    std::fs::read(dir.join(MARKER)).ok() // fsguard: allow(test fixture)
}

/// A folder created without a marker, as another program would.
fn unmarked(dir: &Path) {
    with_parent(dir, Perms::CREATE, |g| {
        Ok(g.create_dir_with(dir, DirOptions::default())?)
    })
    .unwrap();
}

#[test]
fn old_markers_are_upgraded_once_and_the_folder_can_be_removed() {
    let tmp = TestDir::new("old-markers");
    let data = tmp.join("data");
    let ocr = data.join("models").join("ocr");
    let attachments = data.join("history").join("attachments");
    create_dirs(&ocr).unwrap();
    create_dirs(&attachments).unwrap();
    write(ocr.join("det.onnx"), b"model").unwrap();
    let all = [
        data.clone(),
        data.join("models"),
        ocr.clone(),
        data.join("history"),
        attachments.clone(),
    ];
    for d in &all {
        make_old(d);
    }

    // fsguard 1.0 refuses the old markers.
    let e = remove_owned_dir(&data, TreeOptions::default()).unwrap_err();
    assert_eq!(e.code(), Code::MarkerMissing);
    assert!(exists(ocr.join("det.onnx")).unwrap());

    let done = markers::upgrade_tree(&data);
    assert_eq!(done.markers, all.len(), "{:?}", done.problems);
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    for d in &all {
        assert_eq!(
            marker_bytes(d).unwrap(),
            markers::marker_line().as_bytes(),
            "{}",
            d.display()
        );
    }
    // A second run finds nothing to do and changes nothing.
    let again = markers::upgrade_tree(&data);
    assert_eq!((again.markers, again.problems.len()), (0, 0));
    assert_eq!(
        marker_bytes(&data).unwrap(),
        markers::marker_line().as_bytes()
    );

    // Now the delete that needs the marker goes through.
    remove_owned_dir(&data, TreeOptions::default()).unwrap();
    assert!(!exists(&data).unwrap());
}

#[test]
fn deletes_upgrade_old_markers_only_in_emberwicks_own_folders() {
    let tmp = TestDir::new("old-markers-own");
    let data = tmp.join("data");
    let package = data.join("models").join("ocr");
    let conversation = data.join("history").join("attachments").join("7");
    create_dirs(&package).unwrap();
    create_dirs(&conversation).unwrap();
    write(conversation.join("bild.png"), b"png").unwrap();
    let all = [
        data.clone(),
        data.join("models"),
        package.clone(),
        data.join("history"),
        data.join("history").join("attachments"),
        conversation.clone(),
    ];
    for d in &all {
        make_old(d);
    }

    // Not one of Emberwick's own folders: refused, and the old markers stay as they are.
    assert_eq!(
        delete_dir(&package).unwrap_err().code(),
        Code::DirectoryNotEmpty
    );
    let history = TreeOptions::default();
    let e = delete_tree(data.join("history"), history).unwrap_err();
    assert_eq!(e.code(), Code::MarkerMissing);
    let e = remove_owned_dir(&data, TreeOptions::default()).unwrap_err();
    assert_eq!(e.code(), Code::MarkerMissing);
    for d in &all {
        assert_eq!(marker_bytes(d).unwrap(), b"", "{}", d.display());
    }

    // Emberwick's own: each delete upgrades what stops it and goes through.
    markers::add_own(&data);
    // A model package folder that holds nothing but its marker.
    delete_dir(&package).unwrap();
    // A conversation's attachments: old markers in subfolders too.
    delete_tree(data.join("history"), history).unwrap();
    assert_eq!(marker_bytes(&data).unwrap(), b"");
    // The uninstall.
    remove_owned_dir(&data, TreeOptions::default()).unwrap();
    assert!(!exists(&data).unwrap());
}

/// Entries named like the marker that are not a marker of fsguard 0.1.0, written directly
/// (fsguard refuses the name): a junction to a folder, a second hard link and (if this
/// account may create one) a symlink to an empty file, an empty file under another
/// spelling, and a valid marker of another program. Returns whether the symlink exists.
// fsguard: allow(test fixture: links and files with the reserved marker name)
#[allow(clippy::disallowed_methods)]
fn lookalikes(cases: &Path, empty: &Path, target_dir: &Path) -> bool {
    let marker = |case: &str| cases.join(case).join(MARKER);
    junction_for_tests(target_dir, &marker("junction")).unwrap();
    std::fs::hard_link(empty, marker("hard-link")).unwrap(); // fsguard: allow(test fixture)
    // Symlinks need developer mode or admin rights; without, the junction covers links.
    // fsguard: allow(test fixture)
    let symlink = std::os::windows::fs::symlink_file(empty, marker("symlink"));
    if symlink.is_err() {
        eprintln!("Symlink nicht angelegt (Entwicklermodus aus): nur die Junction geprüft");
    }
    // fsguard: allow(test fixture)
    std::fs::write(cases.join("spelling").join(".FSGUARD-OWNED"), b"").unwrap();
    // fsguard: allow(test fixture)
    std::fs::write(marker("foreign-id"), b"fsguard-owned:fsguard\n").unwrap();
    symlink.is_ok()
}

/// Removes what [`lookalikes`] wrote; fsguard does not delete entries with the reserved name.
// fsguard: allow(test cleanup: entries with the reserved marker name)
#[allow(clippy::disallowed_methods)]
fn remove_lookalikes(cases: &Path) {
    let _ = std::fs::remove_dir(cases.join("junction").join(MARKER)); // fsguard: allow(test cleanup)
    for case in ["hard-link", "symlink", "spelling", "foreign-id"] {
        let _ = std::fs::remove_file(cases.join(case).join(MARKER)); // fsguard: allow(test cleanup)
    }
}

#[test]
fn folders_that_do_not_exist_yet_upgrade_nothing_and_report_nothing() {
    let tmp = TestDir::new("old-markers-missing");
    for dir in [tmp.join("missing"), tmp.join("no-parent").join("missing")] {
        let done = markers::upgrade_tree(&dir);
        assert_eq!(done.markers, 0);
        assert!(done.problems.is_empty(), "{dir:?}: {:?}", done.problems);
    }
}

#[test]
fn links_and_lookalikes_named_like_the_marker_are_left_alone() {
    let tmp = TestDir::new("old-markers-links");
    let cases = tmp.join("cases");
    create_dirs(&cases).unwrap();
    for case in ["junction", "hard-link", "symlink", "spelling", "foreign-id"] {
        unmarked(&cases.join(case));
    }
    let target_dir = tmp.join("target");
    create_dirs(&target_dir).unwrap();
    write(target_dir.join("keep.txt"), b"keep").unwrap();
    let empty = tmp.join("empty.txt");
    write(&empty, b"").unwrap();
    let symlink = lookalikes(&cases, &empty, &target_dir);

    let done = markers::upgrade_tree(&cases);
    let after = (
        read(&empty).unwrap(),
        read(target_dir.join("keep.txt")).unwrap(),
        marker_bytes(&cases.join("spelling")).unwrap(),
        marker_bytes(&cases.join("foreign-id")).unwrap(),
        remove_owned_dir(cases.join("foreign-id"), TreeOptions::default()).map_err(|e| e.code()),
        marker_bytes(&cases.join("symlink")),
    );
    remove_lookalikes(&cases);

    assert_eq!(done.markers, 0, "{:?}", done.problems);
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    assert_eq!(after.0, b"", "the links' target stays empty");
    assert_eq!(after.1, b"keep");
    assert_eq!(after.2, b"");
    assert_eq!(after.3, b"fsguard-owned:fsguard\n");
    // Another program's marker is not Emberwick's.
    assert_eq!(after.4, Err(Code::MarkerMissing));
    if symlink {
        assert_eq!(after.5.unwrap(), b"");
    }
}
