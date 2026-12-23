//! Registration of the sparse package through the WinRT `PackageManager`, the
//! same service `Add-AppxPackage` uses, without starting PowerShell.

use std::path::Path;

use windows::Foundation::Uri;
use windows::Management::Deployment::{
    AddPackageOptions, DeploymentResult, PackageManager, RemovalOptions,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::HSTRING;

use pilotlight_core::app::{PACKAGE_NAME, PACKAGE_PUBLISHER};
use pilotlight_setup::appx::{Installed, Version};

fn fail(e: windows::core::Error) -> String {
    e.message()
}

fn init() {
    // SAFETY: plain call; the worker thread may already be initialized.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// The package as registered for the current user, if it is.
pub fn find() -> Result<Option<Installed>, String> {
    init();
    let pm = PackageManager::new().map_err(fail)?;
    let found = pm
        .FindPackagesByUserSecurityIdNamePublisher(
            &HSTRING::new(),
            &HSTRING::from(PACKAGE_NAME),
            &HSTRING::from(PACKAGE_PUBLISHER),
        )
        .map_err(fail)?;
    let it = found.First().map_err(fail)?;
    if !it.HasCurrent().map_err(fail)? {
        return Ok(None);
    }
    let p = it.Current().map_err(fail)?;
    let id = p.Id().map_err(fail)?;
    let v = id.Version().map_err(fail)?;
    Ok(Some(Installed {
        full_name: id.FullName().map_err(fail)?.to_string_lossy(),
        family_name: id.FamilyName().map_err(fail)?.to_string_lossy(),
        version: Version {
            major: v.Major,
            minor: v.Minor,
            build: v.Build,
            revision: v.Revision,
        },
        // Not every package has one; an error here just means "none".
        external: p
            .EffectiveExternalPath()
            .ok()
            .map(|s| s.to_string_lossy())
            .filter(|s| !s.is_empty()),
        dev_mode: p.IsDevelopmentMode().unwrap_or(false),
    }))
}

fn file_uri(path: &Path) -> Result<Uri, String> {
    let mut text = String::from("file:///");
    for c in path.to_string_lossy().chars() {
        match c {
            '\\' => text.push('/'),
            ' ' => text.push_str("%20"),
            '%' => text.push_str("%25"),
            '#' => text.push_str("%23"),
            c => text.push(c),
        }
    }
    Uri::CreateUri(&HSTRING::from(text)).map_err(fail)
}

fn check(result: DeploymentResult) -> Result<(), String> {
    let code = result.ExtendedErrorCode().map_err(fail)?;
    if code.is_ok() {
        return Ok(());
    }
    let text = result
        .ErrorText()
        .map(|t| t.to_string_lossy())
        .unwrap_or_default();
    Err(format!("{} ({code})", text.trim()))
}

/// Registers `msix` with `external_dir` as the folder of its programs. With
/// `any_version`, a lower version may replace a higher one in place.
pub fn register(msix: &Path, external_dir: &Path, any_version: bool) -> Result<(), String> {
    init();
    let pm = PackageManager::new().map_err(fail)?;
    let options = AddPackageOptions::new().map_err(fail)?;
    options
        .SetExternalLocationUri(&file_uri(external_dir)?)
        .map_err(fail)?;
    options
        .SetForceUpdateFromAnyVersion(any_version)
        .map_err(fail)?;
    let op = pm
        .AddPackageByUriAsync(&file_uri(msix)?, &options)
        .map_err(fail)?;
    check(op.join().map_err(fail)?)
}

pub fn remove(full_name: &str) -> Result<(), String> {
    init();
    let pm = PackageManager::new().map_err(fail)?;
    let op = pm
        .RemovePackageWithOptionsAsync(&HSTRING::from(full_name), RemovalOptions::None)
        .map_err(fail)?;
    check(op.join().map_err(fail)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_escape_what_uris_cannot_hold() {
        let uri = file_uri(Path::new(
            r"C:\Users\Jörg K\AppData\Local\Programs\CircleToSearch",
        ))
        .unwrap();
        let text = uri.AbsoluteUri().unwrap().to_string_lossy();
        assert!(text.starts_with("file:///C:/Users/J"), "{text}");
        assert!(
            text.contains("K/AppData/Local/Programs/CircleToSearch"),
            "{text}"
        );
        assert!(!text.contains(' '));
    }

    /// Read-only: lists the registration of this user, if any.
    #[test]
    fn lookup_does_not_fail() {
        let found = find().unwrap();
        if let Some(i) = found {
            assert!(i.full_name.starts_with(PACKAGE_NAME));
        }
    }
}
