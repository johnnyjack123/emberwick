//! What Windows' privacy settings allow (Settings › Privacy & security › Microphone),
//! read from the registry and never changed: the user switches them in Windows Settings
//! ([`MICROPHONE_SETTINGS`]).
//!
//! Windows does not ask desktop programs before they open the microphone; they may as long
//! as the switches allow it, and otherwise opening fails with "access denied". So the apps
//! show the state themselves, before the user turns on something that needs it. The
//! switches live in the consent store of the `CapabilityAccessManager`:
//!
//! - `HKLM\…\ConsentStore\microphone` `Value`: "Microphone access" for the whole device;
//! - `HKCU\…\ConsentStore\microphone` `Value`: "Let apps access your microphone";
//! - `HKCU\…\microphone\<package family>` `Value`: the switch of one app with package
//!   identity, added by Windows when the app first uses the microphone (Microsoft: for
//!   medium-IL apps "the application identity is used to provide individual privacy
//!   toggles");
//! - `HKCU\…\microphone\NonPackaged` `Value`: "Let desktop apps access your microphone",
//!   for programs without package identity; below it one key per program, named by its
//!   path with `#` for `\`, where Windows records use and newer builds keep a switch per
//!   program;
//! - Group Policy "Let Windows apps access the microphone"
//!   (`HKLM\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy`).
//!
//! A value is `Allow`, `Deny` or `Prompt` (Windows asks on first use). `emberwick.exe`
//! and `emberwick-runtime.exe` run with the identity of the sparse package (both as its
//! application `App`), so its package family's switch applies to both;
//! the other programs have no identity (`docs/ui-plan.md`, 6.2, says what was verified
//! and what is assumed).

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::Storage::Packaging::Appx::{
    GetCurrentApplicationUserModelId, GetCurrentPackageFamilyName, GetPackagesByPackageFamily,
    PACKAGE_ID, PackageFamilyNameFromId,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD,
    RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::tr;

/// Opens the microphone page of Windows' privacy settings.
pub const MICROPHONE_SETTINGS: &str = "ms-settings:privacy-microphone";

const STORE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows\AppPrivacy";
const POLICY_VALUE: &str = "LetAppsAccessMicrophone";

/// Whether a program may open the microphone, as far as the privacy settings say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Microphone {
    Allowed,
    /// Windows asks the user the first time the program opens it.
    Ask,
    Blocked(Blocker),
}

/// The switch that keeps the microphone closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// Group Policy of the organisation.
    Policy,
    /// "Microphone access" for the whole device.
    Device,
    /// "Let apps access your microphone".
    Apps,
    /// The program's own switch in the list of apps.
    App,
    /// "Let desktop apps access your microphone".
    DesktopApps,
}

impl Microphone {
    /// `allowed`, `ask` or `blocked`, for logs and the runtime's answers.
    pub fn id(self) -> &'static str {
        match self {
            Microphone::Allowed => "allowed",
            Microphone::Ask => "ask",
            Microphone::Blocked(_) => "blocked",
        }
    }

    pub fn blocker(self) -> Option<Blocker> {
        match self {
            Microphone::Blocked(b) => Some(b),
            _ => None,
        }
    }
}

impl Blocker {
    pub const ALL: [Blocker; 5] = [
        Blocker::Policy,
        Blocker::Device,
        Blocker::Apps,
        Blocker::App,
        Blocker::DesktopApps,
    ];

    /// The blocker an [`id`](Blocker::id) names, as the runtime reports it.
    pub fn from_id(id: &str) -> Option<Blocker> {
        Self::ALL.into_iter().find(|b| b.id() == id)
    }

    /// `policy`, `device`, `apps`, `app` or `desktop_apps`.
    pub fn id(self) -> &'static str {
        match self {
            Blocker::Policy => "policy",
            Blocker::Device => "device",
            Blocker::Apps => "apps",
            Blocker::App => "app",
            Blocker::DesktopApps => "desktop_apps",
        }
    }

    /// For the user: which switch, and where.
    pub fn message(self) -> String {
        match self {
            Blocker::Policy => tr!(
                "Deine Organisation hat den Zugriff auf das Mikrofon gesperrt (Gruppenrichtlinie).",
                "Your organization has blocked access to the microphone (Group Policy)."
            )
            .into(),
            Blocker::Device => tr!(
                "„Zugriff auf das Mikrofon“ ist für dieses Gerät ausgeschaltet (Windows-Einstellungen › Datenschutz und Sicherheit › Mikrofon).",
                "\"Microphone access\" is off for this device (Windows Settings › Privacy & security › Microphone)."
            )
            .into(),
            Blocker::Apps => tr!(
                "„Apps den Zugriff auf das Mikrofon erlauben“ ist ausgeschaltet (Windows-Einstellungen › Datenschutz und Sicherheit › Mikrofon).",
                "\"Let apps access your microphone\" is off (Windows Settings › Privacy & security › Microphone)."
            )
            .into(),
            Blocker::App => tr!(
                "{app} ist in der Liste der Apps ausgeschaltet (Windows-Einstellungen › Datenschutz und Sicherheit › Mikrofon).",
                "{app} is turned off in the list of apps (Windows Settings › Privacy & security › Microphone).",
                app = crate::app::DISPLAY_NAME
            ),
            Blocker::DesktopApps => tr!(
                "„Desktop-Apps den Zugriff auf das Mikrofon erlauben“ ist ausgeschaltet (Windows-Einstellungen › Datenschutz und Sicherheit › Mikrofon).",
                "\"Let desktop apps access your microphone\" is off (Windows Settings › Privacy & security › Microphone)."
            )
            .into(),
        }
    }
}

/// Whose switches count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    /// A process with package identity, by package family name.
    Package(String),
    /// A desktop program without package identity, by its path if known.
    Program(Option<PathBuf>),
}

impl Subject {
    /// This process.
    pub fn current() -> Subject {
        current_package_family().map_or_else(
            || Subject::Program(std::env::current_exe().ok()),
            Subject::Package,
        )
    }

    /// `emberwick.exe` (assistant, wake word in the runtime), seen from any of our
    /// programs: it has the sparse package's identity once the package is registered for
    /// this user. The client app and the runtime manager have none of their own.
    pub fn emberwick() -> Subject {
        match package_family(crate::app::PACKAGE_NAME, crate::app::PACKAGE_PUBLISHER) {
            Some(family) if family_registered(&family) => Subject::Package(family),
            _ => Subject::Program(
                crate::paths::exe_dir().map(|d| d.join(crate::app::EXE_NAME)),
            ),
        }
    }
}

/// The key Windows keeps for a program without identity: its path with `#` for `\`.
fn program_key(exe: &Path) -> String {
    exe.to_string_lossy().replace('\\', "#")
}

/// The microphone for this process.
pub fn microphone() -> Microphone {
    microphone_for(&Subject::current())
}

/// The microphone for `subject`.
pub fn microphone_for(subject: &Subject) -> Microphone {
    decide(&Reading::read(subject), subject)
}

/// One switch as stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Switch {
    Allow,
    Deny,
    Prompt,
    /// Not there (yet) or unreadable: Windows' default, which allows.
    #[default]
    Unset,
}

impl Switch {
    fn parse(value: Option<String>) -> Switch {
        match value.as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("Allow") => Switch::Allow,
            Some(v) if v.eq_ignore_ascii_case("Deny") => Switch::Deny,
            Some(v) if v.eq_ignore_ascii_case("Prompt") => Switch::Prompt,
            _ => Switch::Unset,
        }
    }
}

/// Group Policy for this subject.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Policy {
    #[default]
    UserInControl,
    ForceAllow,
    ForceDeny,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reading {
    policy: Policy,
    device: Switch,
    apps: Switch,
    /// The program's own switch: the package family's, or the one of a program without
    /// identity.
    app: Switch,
    desktop_apps: Switch,
}

impl Reading {
    fn read(subject: &Subject) -> Reading {
        let mut r = Reading {
            device: Switch::parse(reg_string(HKEY_LOCAL_MACHINE, STORE, "Value")),
            apps: Switch::parse(reg_string(HKEY_CURRENT_USER, STORE, "Value")),
            desktop_apps: Switch::parse(reg_string(
                HKEY_CURRENT_USER,
                &format!(r"{STORE}\NonPackaged"),
                "Value",
            )),
            ..Reading::default()
        };
        match subject {
            Subject::Package(family) => {
                r.app = Switch::parse(reg_string(
                    HKEY_CURRENT_USER,
                    &format!(r"{STORE}\{family}"),
                    "Value",
                ));
                r.policy = policy_for(family);
            }
            Subject::Program(Some(exe)) => {
                r.app = Switch::parse(reg_string(
                    HKEY_CURRENT_USER,
                    &format!(r"{STORE}\NonPackaged\{}", program_key(exe)),
                    "Value",
                ));
            }
            Subject::Program(None) => {}
        }
        r
    }
}

/// The Group Policy "Let Windows apps access the microphone": a default (0 user in
/// control, 1 force allow, 2 force deny) and lists of package families that override it.
fn policy_for(family: &str) -> Policy {
    let listed = |suffix: &str| {
        reg_multi_string(HKEY_LOCAL_MACHINE, POLICY, &format!("{POLICY_VALUE}_{suffix}"))
            .iter()
            .any(|f| f.trim().eq_ignore_ascii_case(family))
    };
    if listed("ForceDenyTheseApps") {
        Policy::ForceDeny
    } else if listed("ForceAllowTheseApps") {
        Policy::ForceAllow
    } else if listed("UserInControlOfTheseApps") {
        Policy::UserInControl
    } else {
        match reg_dword(HKEY_LOCAL_MACHINE, POLICY, POLICY_VALUE) {
            Some(1) => Policy::ForceAllow,
            Some(2) => Policy::ForceDeny,
            _ => Policy::UserInControl,
        }
    }
}

/// The first switch that blocks wins, from the device down to the program. The policy
/// concerns apps with identity only. For programs without identity only the device, the
/// desktop-apps switch and their own switch count: whether "Let apps access your
/// microphone" also covers them is not documented, and claiming a block that is not there
/// would keep the user from turning on what works.
fn decide(r: &Reading, subject: &Subject) -> Microphone {
    let packaged = matches!(subject, Subject::Package(_));
    if packaged && r.policy == Policy::ForceDeny {
        return Microphone::Blocked(Blocker::Policy);
    }
    if r.device == Switch::Deny {
        return Microphone::Blocked(Blocker::Device);
    }
    if !packaged {
        return if r.desktop_apps == Switch::Deny {
            Microphone::Blocked(Blocker::DesktopApps)
        } else if r.app == Switch::Deny {
            Microphone::Blocked(Blocker::App)
        } else {
            Microphone::Allowed
        };
    }
    if r.policy == Policy::ForceAllow {
        return Microphone::Allowed;
    }
    if r.apps == Switch::Deny {
        return Microphone::Blocked(Blocker::Apps);
    }
    match r.app {
        Switch::Deny => Microphone::Blocked(Blocker::App),
        Switch::Prompt => Microphone::Ask,
        Switch::Allow | Switch::Unset => Microphone::Allowed,
    }
}

/// The application this process runs as (`Emberwick.App_ka8g0gt6d0c2y!App`), if it
/// has package identity.
pub fn current_app_id() -> Option<String> {
    let mut len = 0u32;
    // SAFETY: the first call only reports the length.
    let rc = unsafe { GetCurrentApplicationUserModelId(&mut len, None) };
    if rc != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds `len` characters.
    let rc = unsafe { GetCurrentApplicationUserModelId(&mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (rc == ERROR_SUCCESS).then(|| from_wide(&buf))
}

/// Package family name of this process, if it has package identity.
fn current_package_family() -> Option<String> {
    let mut len = 0u32;
    // SAFETY: the first call only reports the length.
    let rc = unsafe { GetCurrentPackageFamilyName(&mut len, None) };
    if rc != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds `len` characters.
    let rc = unsafe { GetCurrentPackageFamilyName(&mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (rc == ERROR_SUCCESS).then(|| from_wide(&buf))
}

/// The family name Windows derives from a package's name and publisher
/// (`Emberwick.App_ka8g0gt6d0c2y`).
pub fn package_family(name: &str, publisher: &str) -> Option<String> {
    let mut name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut publisher: Vec<u16> = publisher.encode_utf16().chain([0]).collect();
    let id = PACKAGE_ID {
        name: PWSTR(name.as_mut_ptr()),
        publisher: PWSTR(publisher.as_mut_ptr()),
        ..PACKAGE_ID::default()
    };
    let mut len = 0u32;
    // SAFETY: `id` points at the two buffers above, which outlive both calls; the first
    // call only reports the length.
    let rc = unsafe { PackageFamilyNameFromId(&id, &mut len, None) };
    if rc != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: as above; `buf` holds `len` characters.
    let rc = unsafe { PackageFamilyNameFromId(&id, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (rc == ERROR_SUCCESS).then(|| from_wide(&buf))
}

/// Whether a package of `family` is registered for this user.
fn family_registered(family: &str) -> bool {
    let (mut count, mut len) = (0u32, 0u32);
    // SAFETY: asks only for the counts.
    let rc = unsafe {
        GetPackagesByPackageFamily(&HSTRING::from(family), &mut count, None, &mut len, None)
    };
    (rc == ERROR_SUCCESS || rc == ERROR_INSUFFICIENT_BUFFER) && count > 0
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Reads a value with `RegGetValueW`, which opens the key for reading only.
fn reg_raw(root: HKEY, subkey: &str, value: &str, flags: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let subkey = HSTRING::from(subkey);
    let value = HSTRING::from(value);
    let mut size = 0u32;
    // SAFETY: asks for the size only.
    let rc: WIN32_ERROR = unsafe {
        RegGetValueW(root, &subkey, PCWSTR(value.as_ptr()), flags, None, None, Some(&mut size))
    };
    if rc != ERROR_SUCCESS || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` holds `size` bytes.
    let rc = unsafe {
        RegGetValueW(
            root,
            &subkey,
            PCWSTR(value.as_ptr()),
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    (rc == ERROR_SUCCESS).then(|| {
        buf.truncate(size as usize);
        buf
    })
}

fn wide(bytes: &[u8]) -> Vec<u16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|&p| u16::from_le_bytes(p)).collect()
}

fn reg_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    reg_raw(root, subkey, value, RRF_RT_REG_SZ).map(|b| from_wide(&wide(&b)))
}

fn reg_dword(root: HKEY, subkey: &str, value: &str) -> Option<u32> {
    let b = reg_raw(root, subkey, value, RRF_RT_REG_DWORD)?;
    Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))
}

fn reg_multi_string(root: HKEY, subkey: &str, value: &str) -> Vec<String> {
    let Some(b) = reg_raw(root, subkey, value, RRF_RT_REG_MULTI_SZ) else {
        return Vec::new();
    };
    wide(&b)
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packaged() -> Subject {
        Subject::Package("Emberwick.App_ka8g0gt6d0c2y".into())
    }

    fn program() -> Subject {
        Subject::Program(Some(PathBuf::from(r"C:\Programme\Emberwick\emberwick-runtime-manager.exe")))
    }

    #[test]
    fn the_first_switch_that_blocks_wins() {
        let open = Reading {
            device: Switch::Allow,
            apps: Switch::Allow,
            app: Switch::Allow,
            desktop_apps: Switch::Allow,
            ..Reading::default()
        };
        assert_eq!(decide(&open, &packaged()), Microphone::Allowed);
        assert_eq!(decide(&Reading::default(), &packaged()), Microphone::Allowed, "nothing set yet");
        let with = |f: fn(&mut Reading)| {
            let mut r = open;
            f(&mut r);
            r
        };
        let device_off = with(|r| r.device = Switch::Deny);
        assert_eq!(decide(&device_off, &packaged()), Microphone::Blocked(Blocker::Device));
        assert_eq!(decide(&device_off, &program()), Microphone::Blocked(Blocker::Device));
        let apps_off = with(|r| r.apps = Switch::Deny);
        assert_eq!(decide(&apps_off, &packaged()), Microphone::Blocked(Blocker::Apps));
        assert_eq!(decide(&apps_off, &program()), Microphone::Allowed);
        let app_off = with(|r| r.app = Switch::Deny);
        assert_eq!(decide(&app_off, &packaged()), Microphone::Blocked(Blocker::App));
        assert_eq!(decide(&app_off, &program()), Microphone::Blocked(Blocker::App));
        assert_eq!(decide(&with(|r| r.app = Switch::Prompt), &packaged()), Microphone::Ask);
        // The desktop-apps switch is not the one of a program with identity.
        let desktop_off = with(|r| r.desktop_apps = Switch::Deny);
        assert_eq!(decide(&desktop_off, &packaged()), Microphone::Allowed);
        assert_eq!(
            decide(&desktop_off, &program()),
            Microphone::Blocked(Blocker::DesktopApps)
        );
        // Group Policy over the user's switches, for apps with identity only.
        let denied = with(|r| r.policy = Policy::ForceDeny);
        assert_eq!(decide(&denied, &packaged()), Microphone::Blocked(Blocker::Policy));
        assert_eq!(decide(&denied, &program()), Microphone::Allowed);
        let forced = with(|r| {
            r.policy = Policy::ForceAllow;
            r.app = Switch::Deny;
        });
        assert_eq!(decide(&forced, &packaged()), Microphone::Allowed);
    }

    #[test]
    fn switches_read_like_the_registry_writes_them() {
        assert_eq!(Switch::parse(Some("Allow".into())), Switch::Allow);
        assert_eq!(Switch::parse(Some("deny".into())), Switch::Deny);
        assert_eq!(Switch::parse(Some("Prompt".into())), Switch::Prompt);
        assert_eq!(Switch::parse(Some("sonstwas".into())), Switch::Unset);
        assert_eq!(Switch::parse(None), Switch::Unset);
    }

    #[test]
    fn every_blocker_says_where_to_look() {
        for lang in crate::i18n::Lang::ALL {
            let _l = crate::i18n::scoped(lang);
            for b in Blocker::ALL {
                assert!(!b.message().is_empty() && !b.id().is_empty());
                assert_eq!(Blocker::from_id(b.id()), Some(b));
            }
        }
        assert_eq!(Microphone::Blocked(Blocker::App).id(), "blocked");
        assert_eq!(Microphone::Blocked(Blocker::App).blocker(), Some(Blocker::App));
        assert_eq!(Blocker::from_id("speaker"), None);
    }

    #[test]
    fn the_package_family_matches_the_registered_one() {
        assert_eq!(
            package_family(crate::app::PACKAGE_NAME, crate::app::PACKAGE_PUBLISHER).as_deref(),
            Some("Emberwick.App_ka8g0gt6d0c2y")
        );
    }

    /// Reads the real settings of this machine; only checks that reading works.
    #[test]
    fn reading_the_real_settings_does_not_fail() {
        let _ = microphone();
        let _ = microphone_for(&Subject::emberwick());
        // A test process has no package identity.
        assert!(matches!(Subject::current(), Subject::Program(Some(_))));
    }

    #[test]
    fn programs_without_identity_are_known_by_path() {
        assert_eq!(
            program_key(Path::new(r"C:\Program Files\obs-studio\bin\64bit\obs64.exe")),
            "C:#Program Files#obs-studio#bin#64bit#obs64.exe"
        );
    }
}
