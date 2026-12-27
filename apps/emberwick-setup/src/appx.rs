//! The sparse package that gives `emberwick.exe` identity for the Copilot key: its
//! version, the manifest per architecture, and what the setup does with an
//! already registered package.
//!
//! The setup cannot re-sign the package on the user's machine, so the version is
//! fixed when the build signs it. It is derived from the build time, which makes
//! every build newer than the one before without keeping any state.

use std::fmt;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub revision: u16,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}.{}.{}",
            self.major, self.minor, self.build, self.revision
        )
    }
}

impl Version {
    pub fn parse(text: &str) -> Result<Version, String> {
        let parts: Vec<u16> = text
            .trim()
            .split('.')
            .map(|p| p.parse::<u16>())
            .collect::<Result<_, _>>()
            .map_err(|_| format!("ungültige Paketversion „{text}“"))?;
        match parts[..] {
            [major, minor, build, revision] => Ok(Version {
                major,
                minor,
                build,
                revision,
            }),
            _ => Err(format!("ungültige Paketversion „{text}“")),
        }
    }
}

/// 2025-01-01 00:00 UTC.
const EPOCH: u64 = 1_735_689_600;

/// Package version of a build at `unix_secs`: major and minor of the app, then the
/// days since 2025-01-01 and the UTC minute of that day. `register-signed.ps1`
/// bumps the revision of whatever is installed, so both stay ordered.
pub fn build_version(app_version: &str, unix_secs: u64) -> Result<Version, String> {
    let mut parts = app_version.split(['.', '-', '+']);
    let mut next = || {
        parts
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .ok_or_else(|| format!("ungültige App-Version „{app_version}“"))
    };
    let (major, minor) = (next()?, next()?);
    let since = unix_secs
        .checked_sub(EPOCH)
        .ok_or("Systemzeit liegt vor 2025")?;
    let days = u16::try_from(since / 86_400).map_err(|_| "Systemzeit zu weit in der Zukunft")?;
    Ok(Version {
        major,
        minor,
        build: days,
        revision: ((since % 86_400) / 60) as u16,
    })
}

/// Architecture names as the package manifest spells them.
pub fn package_arch(rust_arch: &str) -> Option<&'static str> {
    match rust_arch {
        "aarch64" | "arm64" => Some("arm64"),
        "x86_64" | "x64" | "amd64" => Some("x64"),
        _ => None,
    }
}

/// Byte range of the value of `attr` inside the `<Identity …/>` element.
fn identity_attr(xml: &str, attr: &str) -> Result<std::ops::Range<usize>, String> {
    let start = xml.find("<Identity").ok_or("Manifest ohne <Identity>")?;
    let end = start
        + xml[start..]
            .find('>')
            .ok_or("<Identity> nicht geschlossen")?;
    let element = &xml[start..end];
    let key = format!(" {attr}=\"");
    let at = element
        .find(&key)
        .ok_or_else(|| format!("<Identity> ohne {attr}"))?;
    let value_start = start + at + key.len();
    let len = xml[value_start..end]
        .find('"')
        .ok_or_else(|| format!("{attr} nicht geschlossen"))?;
    Ok(value_start..value_start + len)
}

pub fn identity(xml: &str, attr: &str) -> Result<String, String> {
    Ok(xml[identity_attr(xml, attr)?].to_string())
}

/// Sets version and architecture of the package identity; the rest of the
/// manifest stays byte for byte as checked in.
pub fn stamp_manifest(xml: &str, arch: &str, version: Version) -> Result<String, String> {
    let mut out = xml.to_string();
    let range = identity_attr(&out, "Version")?;
    out.replace_range(range, &version.to_string());
    let range = identity_attr(&out, "ProcessorArchitecture")?;
    out.replace_range(range, arch);
    Ok(out)
}

/// A registration of the package found for the current user.
#[derive(Clone, Debug)]
pub struct Installed {
    pub full_name: String,
    pub family_name: String,
    pub version: Version,
    /// Folder the package points at (`-ExternalLocation`).
    pub external: Option<String>,
    /// Registered unsigned with `register-dev.ps1`.
    pub dev_mode: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Not registered yet.
    Register,
    /// Same version, same folder: nothing to do.
    Keep,
    /// Older version installed: update in place, which keeps the Copilot key
    /// choice in Settings.
    Update,
    /// Newer version installed (a later dev build): allowed over it in place.
    Downgrade,
    /// Same version in another folder, or the unsigned dev registration: neither
    /// can be updated in place, so remove and register again. Settings may then
    /// forget the Copilot key choice.
    Reinstall,
}

pub fn plan(installed: Option<&Installed>, payload: Version, install_dir: &Path) -> Plan {
    let Some(i) = installed else {
        return Plan::Register;
    };
    if i.dev_mode {
        return Plan::Reinstall;
    }
    let same_dir = i
        .external
        .as_deref()
        .is_some_and(|e| same_path(Path::new(e), install_dir));
    match i.version.cmp(&payload) {
        std::cmp::Ordering::Equal if same_dir => Plan::Keep,
        std::cmp::Ordering::Equal => Plan::Reinstall,
        std::cmp::Ordering::Less => Plan::Update,
        std::cmp::Ordering::Greater => Plan::Downgrade,
    }
}

/// Windows paths compare case-insensitively and with or without a trailing
/// separator.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    norm(a) == norm(b)
}

/// AUMID of the package's app, as the shell stores it for the Copilot key.
pub fn app_user_model_id(family_name: &str) -> String {
    format!("{family_name}!App")
}

/// Package family name as Windows derives it from name and publisher, so no
/// publisher hash has to be written down anywhere (it changes with the
/// certificate subject).
pub fn family_name(name: &str, publisher: &str) -> String {
    format!("{name}_{}", publisher_id(publisher))
}

/// Windows' publisher id: the first 64 bits of SHA-256 over the UTF-16LE
/// publisher, padded with one zero bit to 65 and written as 13 digits of
/// Crockford's base32 in lower case.
pub fn publisher_id(publisher: &str) -> String {
    use sha2::{Digest, Sha256};
    const DIGITS: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let utf16: Vec<u8> = publisher
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let hash = Sha256::digest(&utf16);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash[..8]);
    let bits = u128::from(u64::from_be_bytes(first)) << 1;
    (0..13)
        .map(|i| DIGITS[((bits >> (60 - 5 * i)) & 31) as usize] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_parse_print_and_order() {
        assert_eq!(v("0.1.722.845").to_string(), "0.1.722.845");
        assert!(v("0.1.0.9") < v("0.1.1.0"));
        assert!(v("0.1.722.845") > v("0.1.0.2"));
        assert!(Version::parse("1.2.3").is_err());
        assert!(Version::parse("1.2.3.70000").is_err());
    }

    #[test]
    fn build_versions_grow_with_time() {
        // 2026-12-23 12:34 UTC.
        let t = 1_798_029_240;
        let a = build_version("0.1.0", t).unwrap();
        assert_eq!(a, v("0.1.721.754"));
        let b = build_version("0.1.0", t + 60).unwrap();
        let c = build_version("0.1.0", t + 86_400).unwrap();
        assert!(a < b && b < c);
        // Newer than anything register-signed.ps1 produced from 0.1.0.0.
        assert!(a > v("0.1.0.65535"));
        assert!(build_version("0.2.0-beta", t).unwrap() > a);
        assert!(build_version("x", t).is_err());
        assert!(build_version("0.1.0", 0).is_err());
    }

    const MANIFEST: &str = r#"<Package>
  <Identity Name="Example.App" Publisher="CN=Example" Version="0.1.0.0" ProcessorArchitecture="arm64" />
  <Properties><DisplayName>Version="9.9.9.9"</DisplayName></Properties>
</Package>"#;

    #[test]
    fn stamping_touches_only_the_identity() {
        let out = stamp_manifest(MANIFEST, "x64", v("0.1.721.754")).unwrap();
        assert!(out.contains(r#"Version="0.1.721.754" ProcessorArchitecture="x64""#));
        assert!(out.contains(r#"<DisplayName>Version="9.9.9.9"</DisplayName>"#));
        assert_eq!(identity(&out, "Name").unwrap(), "Example.App");
        assert_eq!(identity(&out, "Publisher").unwrap(), "CN=Example");
        let undone = out
            .replace("0.1.721.754", "0.1.0.0")
            .replace("\"x64\"", "\"arm64\"");
        assert_eq!(undone, MANIFEST);
        assert!(stamp_manifest("<Package/>", "x64", v("1.0.0.0")).is_err());
    }

    #[test]
    fn the_checked_in_manifest_can_be_stamped() {
        let xml = include_str!("../../../packaging/AppxManifest.xml");
        assert_eq!(
            identity(xml, "Name").unwrap(),
            emberwick_core::app::PACKAGE_NAME
        );
        assert_eq!(
            identity(xml, "Publisher").unwrap(),
            emberwick_core::app::PACKAGE_PUBLISHER
        );
        let out = stamp_manifest(xml, "x64", v("0.1.1.1")).unwrap();
        assert_eq!(identity(&out, "ProcessorArchitecture").unwrap(), "x64");
    }

    #[test]
    fn the_manifest_names_the_explorer_command() {
        let xml = include_str!("../../../packaging/AppxManifest.xml");
        let clsid = format!("{:?}", windows::core::GUID::from_u128(emberwick_core::app::EXPLORER_COMMAND_CLSID));
        // Two verbs (folder, background) and the class itself.
        assert_eq!(xml.matches(&format!("Clsid=\"{clsid}\"")).count(), 2, "{clsid}");
        assert!(xml.contains(&format!(
            "<com:Class Id=\"{clsid}\" Path=\"{}\" ThreadingModel=\"STA\" />",
            emberwick_core::app::SHELL_DLL_NAME
        )));
        assert!(xml.contains(r#"<desktop5:ItemType Type="Directory">"#));
        assert!(xml.contains(r#"<desktop5:ItemType Type="Directory\Background">"#));
    }

    /// Windows starts the Explorer command's COM surrogate as the application that
    /// declares the class. While emberwick.exe runs as that application, the start
    /// fails and Windows ends every process of it, the daemon included. emberwick.exe
    /// runs as the application its own manifest names, so the command must belong to
    /// another one (packaging/check-explorer-command.ps1 shows both on Windows).
    #[test]
    fn the_explorer_command_runs_apart_from_emberwick_exe() {
        let xml = include_str!("../../../packaging/AppxManifest.xml");
        let exe = include_str!("../../emberwick/app.manifest");
        let own = exe
            .split("applicationId=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("app.manifest names its application");
        let apps: Vec<&str> = xml.split("<Application ").skip(1).collect();
        let id = |app: &str| {
            app.split("Id=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .map(str::to_owned)
        };
        let exe_app = apps
            .iter()
            .find(|a| id(a).as_deref() == Some(own))
            .expect("the manifest declares emberwick.exe's application");
        assert!(
            !exe_app.contains("com:Extension"),
            "{own} serves the COM class"
        );
        assert!(!exe_app.contains("windows.fileExplorerContextMenus"));
        let command = apps
            .iter()
            .find(|a| a.contains("com:Extension"))
            .expect("an application serves the COM class");
        assert_ne!(id(command).as_deref(), Some(own));
        assert!(command.contains("windows.fileExplorerContextMenus"));
        assert!(command.contains("AppListEntry=\"none\""));
    }

    /// emberwick-runtime.exe runs as emberwick.exe's application: an application every
    /// package version has (Windows refuses to start an exe naming one the registered
    /// package lacks), the package's microphone switch, and not the Explorer command's.
    #[test]
    fn the_runtime_runs_as_emberwick_exes_application() {
        let attr = |text: &str, name: &str| {
            text.split(&format!("{name}=\""))
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .map(str::to_owned)
        };
        let exe = include_str!("../../emberwick/app.manifest");
        let runtime = include_str!("../../../crates/runtime/res/emberwick-runtime.manifest");
        for name in ["publisher", "packageName", "applicationId"] {
            assert_eq!(attr(runtime, name), attr(exe, name), "{name}");
        }
        assert!(attr(runtime, "applicationId").is_some());
    }

    fn installed(version: &str, external: &str, dev_mode: bool) -> Installed {
        Installed {
            full_name: "Emberwick.App_x".into(),
            family_name: family_name("Emberwick.App", "CN=Emberwick"),
            version: v(version),
            external: Some(external.into()),
            dev_mode,
        }
    }

    #[test]
    fn plans_follow_version_and_folder() {
        let dir = Path::new(r"C:\Users\u\AppData\Local\Programs\Emberwick");
        let payload = v("0.1.721.754");
        let here = r"c:\users\u\appdata\local\programs\emberwick\";
        let dev = r"C:\src\emberwick\target\release";
        assert_eq!(plan(None, payload, dir), Plan::Register);
        assert_eq!(
            plan(Some(&installed("0.1.721.754", here, false)), payload, dir),
            Plan::Keep
        );
        assert_eq!(
            plan(Some(&installed("0.1.721.754", dev, false)), payload, dir),
            Plan::Reinstall
        );
        assert_eq!(
            plan(Some(&installed("0.1.0.2", dev, false)), payload, dir),
            Plan::Update
        );
        assert_eq!(
            plan(Some(&installed("0.1.800.1", here, false)), payload, dir),
            Plan::Downgrade
        );
        assert_eq!(
            plan(Some(&installed("0.1.0.2", here, true)), payload, dir),
            Plan::Reinstall
        );
    }

    #[test]
    fn arch_names_and_aumid() {
        assert_eq!(package_arch("aarch64"), Some("arm64"));
        assert_eq!(package_arch("x86_64"), Some("x64"));
        assert_eq!(package_arch("x86"), None);
        assert_eq!(app_user_model_id("Example.App_123"), "Example.App_123!App");
    }

    #[test]
    fn family_names_match_what_windows_derives() {
        // The publisher id of Microsoft's own store apps.
        assert_eq!(
            publisher_id(
                "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US"
            ),
            "8wekyb3d8bbwe"
        );
        let id = publisher_id(emberwick_core::app::PACKAGE_PUBLISHER);
        assert_eq!(id.len(), 13);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        );
    }
}
