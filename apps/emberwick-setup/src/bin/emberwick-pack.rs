//! Build tool for `packaging/build-setup.ps1`.
//!
//! ```text
//! emberwick-pack manifest --arch arm64|x64 --in AppxManifest.xml --out <file>
//!     stamps architecture and build version, prints the version
//! emberwick-pack setup --stub emberwick-setup.exe --out <file> --arch arm64|x64
//!     [--package-version <v>] [--quality 0-11] <name>=<path> ...
//!     appends the payload to the stub; the signed package and its certificate
//!     come together (then with --package-version) or not at all (unsigned
//!     setup without the Copilot key)
//! emberwick-pack list <setup.exe>
//!     prints metadata and files of a setup
//! emberwick-pack package-update --msix <file> --dir <folder> --version <v>
//! emberwick-pack package-remove
//!     register (or update) and remove the sparse package exactly as the setup
//!     and the uninstaller do; only for `packaging/check-explorer-command.ps1`
//!     on a CI runner, as they change the system
//! ```

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use emberwick_core::files;
use emberwick_setup::appx::{self, Version};
use emberwick_setup::names;
use emberwick_setup::package;
use emberwick_setup::payload::{self, Payload, Source};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    // No folders of its own: every file named on the command line gets a grant.
    files::init(files::Role::Tool);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("manifest") => manifest(&args[1..]),
        Some("setup") => setup(&args[1..]),
        Some("list") => list(&args[1..]),
        Some("package-update") => package_update(&args[1..]),
        Some("package-remove") => package_remove(),
        _ => Err(
            "Aufruf: emberwick-pack manifest|setup|list|package-update|package-remove … (siehe Quelltext)"
                .into(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("emberwick-pack: {e}");
            ExitCode::FAILURE
        }
    }
}

type Options = Vec<(String, String)>;

/// `--key value` options; everything else is positional.
fn split(args: &[String]) -> Result<(Options, Vec<String>), String> {
    let mut options = Vec::new();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(key) = a.strip_prefix("--") {
            let value = it.next().ok_or_else(|| format!("--{key} ohne Wert"))?;
            options.push((key.to_string(), value.clone()));
        } else {
            rest.push(a.clone());
        }
    }
    Ok((options, rest))
}

fn option<'a>(options: &'a [(String, String)], key: &str) -> Result<&'a str, String> {
    options
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .ok_or_else(|| format!("--{key} fehlt"))
}

fn arch(options: &[(String, String)]) -> Result<&'static str, String> {
    let given = option(options, "arch")?;
    appx::package_arch(given).ok_or_else(|| format!("unbekannte Architektur {given}"))
}

fn manifest(args: &[String]) -> Result<(), String> {
    let (options, _) = split(args)?;
    let arch = arch(&options)?;
    let input = option(&options, "in")?;
    let output = option(&options, "out")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let version = appx::build_version(APP_VERSION, now)?;
    let xml = files::grant_read(input)
        .and_then(|_read| files::read_to_string(input))
        .map_err(|e| format!("{input}: {e}"))?;
    let stamped = appx::stamp_manifest(&xml, arch, version)?;
    files::write_user_file(output, stamped).map_err(|e| format!("{output}: {e}"))?;
    println!("{version}");
    Ok(())
}

fn setup(args: &[String]) -> Result<(), String> {
    let (options, files) = split(args)?;
    let arch = arch(&options)?;
    let stub_path = option(&options, "stub")?;
    let out = option(&options, "out")?;
    let quality = match option(&options, "quality") {
        Ok(q) => q.parse::<i32>().map_err(|_| "--quality: Zahl 0-11")?,
        Err(_) => 11,
    };
    let sources: Vec<Source> = files
        .iter()
        .map(|f| {
            let (name, path) = f
                .split_once('=')
                .ok_or_else(|| format!("„{f}“ ist nicht <Name>=<Pfad>"))?;
            Ok(Source {
                name: name.to_string(),
                path: PathBuf::from(path),
            })
        })
        .collect::<Result<_, String>>()?;
    let has = |name: &str| sources.iter().any(|s| s.name == name);
    if let Some(needed) = [
        "app/emberwick.exe",
        "app/emberwick-app.exe",
        "app/emberwick-runtime-manager.exe",
    ]
        .into_iter()
        .find(|n| !has(n))
    {
        return Err(format!("{needed} fehlt"));
    }
    let signed = has(names::MSIX);
    if signed != has(names::CERTIFICATE) {
        return Err(format!(
            "{} und {} gehören zusammen: beide oder keins",
            names::MSIX,
            names::CERTIFICATE
        ));
    }
    let package_version = match option(&options, "package-version") {
        Ok(v) => Some(Version::parse(v)?),
        Err(e) if signed => return Err(e),
        Err(_) => None,
    };

    let _read = sources
        .iter()
        .map(|s| files::grant_read(&s.path).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let exe = files::grant_read(stub_path)
        .and_then(|_read| files::read(stub_path))
        .map_err(|e| format!("{stub_path}: {e}"))?;
    let stub = payload::stub_of(&exe).ok_or("Stub ist keine Programmdatei")?;
    if stub.len() != exe.len() {
        return Err("Stub trägt schon ein Paket".into());
    }
    let mut meta = vec![
        (names::META_ARCH.to_string(), arch.to_string()),
        (names::META_APP_VERSION.to_string(), APP_VERSION.to_string()),
    ];
    if let Some(v) = package_version {
        meta.push((names::META_PACKAGE_VERSION.to_string(), v.to_string()));
    }
    let started = std::time::Instant::now();
    let data = payload::pack(&sources, &meta, quality).map_err(|e| e.to_string())?;
    files::write_user_file(out, [stub.as_slice(), &data].concat())
        .map_err(|e| format!("{out}: {e}"))?;

    let _written = files::grant_read(out).map_err(|e| e.to_string())?;
    let opened = Payload::open(Path::new(out))
        .map_err(|e| e.to_string())?
        .ok_or("geschriebenes Paket nicht lesbar")?;
    let raw: u64 = opened.index.entries.iter().map(|e| e.size).sum();
    println!(
        "{out}: Stub {} KB + Paket {} KB (entpackt {} KB, Qualität {quality}, {:.1} s){}",
        stub.len() / 1024,
        data.len() / 1024,
        raw / 1024,
        started.elapsed().as_secs_f64(),
        if signed {
            ""
        } else {
            ", unsigniert: ohne Copilot-Taste"
        }
    );
    Ok(())
}

fn list(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("Pfad fehlt")?;
    let _read = files::grant_read(path).map_err(|e| e.to_string())?;
    let p = Payload::open(Path::new(path))
        .map_err(|e| e.to_string())?
        .ok_or("kein Paket angehängt")?;
    for (k, v) in &p.index.meta {
        println!("{k} = {v}");
    }
    for e in &p.index.entries {
        println!(
            "{:>10} KB  {:>10} KB  {}",
            e.size / 1024,
            e.packed / 1024,
            e.name
        );
    }
    Ok(())
}

/// The setup's registration step, timed; Windows reads the package itself.
fn package_update(args: &[String]) -> Result<(), String> {
    let (options, _) = split(args)?;
    let msix = Path::new(option(&options, "msix")?);
    let dir = Path::new(option(&options, "dir")?);
    let version = Version::parse(option(&options, "version")?)?;
    let _read = files::grant_read(msix).map_err(|e| e.to_string())?;
    files::check(files::Op::Read, msix).map_err(|e| e.to_string())?;
    let installed = package::find()?;
    let plan = appx::plan(installed.as_ref(), version, dir);
    println!(
        "installiert {:?}, neu {version} → {plan:?}",
        installed.as_ref().map(|i| i.full_name.as_str())
    );
    let started = Instant::now();
    let result = package::apply(plan, installed.as_ref(), msix, dir, &mut |line| {
        println!("{line}")
    });
    println!("{:.1} s", started.elapsed().as_secs_f64());
    result
}

/// The uninstaller's removal step, timed.
fn package_remove() -> Result<(), String> {
    let Some(installed) = package::find()? else {
        return Err("Paket nicht registriert".into());
    };
    let started = Instant::now();
    let result = package::unregister(&installed, &mut |line| println!("{line}"));
    println!("{:.1} s", started.elapsed().as_secs_f64());
    result
}
