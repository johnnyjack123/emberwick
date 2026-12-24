//! Ownership markers written by fsguard 0.1.0 (an empty `.fsguard-owned`), upgraded to the
//! format of fsguard 1.0 (`fsguard-owned:<marker id>` and a line feed).
//!
//! fsguard 1.0 does not accept the old markers, and a folder that holds one cannot be
//! removed at all: `delete_tree` refuses it as `marker-missing`, or as `denied-by-pattern`
//! when the old marker lies in a subfolder, and `delete_dir` finds the folder not empty.
//! So uninstalling, deleting a model package or a module's data would fail on every
//! machine where an earlier Emberwick created folders. The upgrade runs only in
//! Emberwick's own folders ([`set_own`]): once in the setup, and otherwise only when a
//! delete there fails for one of those reasons. An upgraded marker is valid and never
//! looked at again.
//!
//! fsguard has no call for this: `create_dir(marker)` writes a marker only into a folder it
//! creates, and every other operation refuses the reserved name. The marker file is
//! therefore opened here directly, and changed only if it is exactly what 0.1.0 wrote: an
//! empty regular file with a single link, stored under the exact name, directly in a real
//! folder (not a link). The folders are found through fsguard's listing, which does not
//! follow links.

use std::ffi::OsString;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    GetFinalPathNameByHandleW,
};

use super::{Code, Kind, MARKER, MARKER_ID, Perms, with_parent};

/// Emberwick's own folders in this process (data, settings, temp; for the setup the program
/// folder): markers are upgraded only in these and below them.
static OWN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A walk stops here; Emberwick's folders are far smaller (a few hundred folders).
const MAX_DIRS: usize = 20_000;
const MAX_DEPTH: usize = 16;

/// What a marker of this version contains (fsguard's specification, section 10.2).
pub(super) fn marker_line() -> String {
    format!("fsguard-owned:{MARKER_ID}\n")
}

pub(super) fn set_own(dirs: Vec<PathBuf>) {
    *OWN.lock().unwrap_or_else(|e| e.into_inner()) = dirs;
}

#[cfg(test)]
pub(super) fn add_own(dir: &Path) {
    OWN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(dir.to_path_buf());
}

fn is_own(path: &Path) -> bool {
    // The comparison is lexical: a path that climbs back out with `..` is never own.
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let path = lower(path);
    OWN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|own| path.starts_with(lower(own)))
}

/// Result of an upgrade.
#[derive(Debug, Default)]
pub struct Upgraded {
    /// Markers rewritten.
    pub markers: usize,
    /// What could not be checked or rewritten, in German for the log.
    pub problems: Vec<String>,
}

/// Upgrades the markers in all of Emberwick's own folders and logs the result.
pub fn upgrade_own() -> Upgraded {
    let own = OWN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut all = Upgraded::default();
    for dir in own {
        let done = upgrade_tree(&dir);
        log(&dir, &done);
        all.markers += done.markers;
        all.problems.extend(done.problems);
    }
    all
}

/// After a delete of `path` failed with `code`: upgrades the markers below `path` if the
/// failure can come from an old marker and `path` lies in Emberwick's own folders. Returns
/// whether a marker was upgraded, that is, whether the delete is worth another try.
pub(super) fn upgrade_for(path: &Path, code: Code) -> bool {
    let from_old_marker = matches!(
        code,
        Code::MarkerMissing | Code::DeniedByPattern | Code::DirectoryNotEmpty
    );
    if !from_old_marker || !is_own(path) {
        return false;
    }
    let done = upgrade_tree(path);
    log(path, &done);
    done.markers > 0
}

fn log(dir: &Path, done: &Upgraded) {
    if done.markers > 0 {
        crate::info!(
            "Dateizugriff: {} Markierungen von fsguard 0.1.0 erneuert in {}",
            done.markers,
            dir.display()
        );
    }
    for p in &done.problems {
        crate::warn!("Dateizugriff: Markierung nicht erneuert: {p}");
    }
}

/// Upgrades the markers in `dir` and in every folder below it. A missing `dir`, or a link
/// in its place, upgrades nothing.
pub(super) fn upgrade_tree(dir: &Path) -> Upgraded {
    let mut done = Upgraded::default();
    // Before a first install not even the parent may exist, and a guard cannot take a
    // missing folder as its root.
    if !super::exists_unguarded(dir) {
        return done;
    }
    // A guard of its own that may only read below the parent, as for `remove_owned_dir`:
    // it tells a link in the folder's place from the folder.
    let walked = with_parent(dir, Perms::READ, |g| {
        if !g.metadata(dir).is_ok_and(|m| m.kind == Kind::Dir) {
            return Ok(());
        }
        let mut stack = vec![(dir.to_path_buf(), 0usize)];
        let mut seen = 0usize;
        while let Some((d, depth)) = stack.pop() {
            seen += 1;
            if seen > MAX_DIRS {
                done.problems.push(format!(
                    "{}: mehr als {MAX_DIRS} Ordner, Rest übersprungen",
                    dir.display()
                ));
                break;
            }
            match upgrade_marker(&d) {
                Ok(true) => done.markers += 1,
                Ok(false) => {}
                Err(e) => done.problems.push(format!("{}: {e}", d.display())),
            }
            if depth == MAX_DEPTH {
                continue;
            }
            match g.list_dir(&d) {
                // Links (junctions, symlinks, mount points) are not followed.
                Ok(entries) => stack.extend(
                    entries
                        .into_iter()
                        .filter(|e| e.kind == Kind::Dir)
                        .map(|e| (e.path, depth + 1)),
                ),
                Err(e) => done.problems.push(format!("{}: {e}", d.display())),
            }
        }
        Ok(())
    });
    if let Err(e) = walked
        && !e.is_not_found()
    {
        done.problems.push(format!("{}: {e}", dir.display()));
    }
    done
}

/// Rewrites the marker directly in `dir` if fsguard 0.1.0 wrote it. `Ok(false)` when there
/// is none or it is anything else: already upgraded, not empty, a link, a folder, a file
/// with a second hard link, or stored under another spelling (`.FSGUARD-OWNED`).
// fsguard: allow(rewrites a marker of fsguard 0.1.0; fsguard refuses the reserved name in every call, see the module comment)
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn upgrade_marker(dir: &Path) -> io::Result<bool> {
    use std::fs::OpenOptions; // fsguard: allow(see above)
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    let reparse = FILE_ATTRIBUTE_REPARSE_POINT.0;
    // The folder itself, not what a link there points to; without delete sharing, so it
    // cannot be renamed or replaced while the marker is checked.
    let folder = OpenOptions::new() // fsguard: allow(see above)
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(dir)?;
    let attrs = folder.metadata()?.file_attributes();
    if attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 || attrs & reparse != 0 {
        return Ok(false);
    }
    // The entry itself, also when it is a link or a folder, which are left alone below.
    // Only reading is shared, so nobody changes, renames or deletes it meanwhile.
    let opened = OpenOptions::new() // fsguard: allow(see above)
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(dir.join(MARKER));
    let mut marker = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let meta = marker.metadata()?;
    let attrs = meta.file_attributes();
    if attrs & (FILE_ATTRIBUTE_DIRECTORY.0 | reparse) != 0 || meta.len() != 0 {
        return Ok(false);
    }
    if links(&marker)? != 1 {
        return Ok(false);
    }
    // Stored under exactly this name, directly in this folder: the normalized paths carry
    // the stored spelling.
    if final_path(&marker)? != final_path(&folder)?.join(MARKER) {
        return Ok(false);
    }
    marker.write_all(marker_line().as_bytes())?;
    marker.sync_all()?;
    Ok(true)
}

fn links(file: &std::fs::File) -> io::Result<u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for the duration of the call; `info` is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }?;
    Ok(info.nNumberOfLinks)
}

fn final_path(file: &std::fs::File) -> io::Result<PathBuf> {
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open for the duration of the call; `buf` is writable.
        let n = unsafe {
            GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED)
        } as usize;
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n < buf.len() {
            buf.truncate(n);
            return Ok(PathBuf::from(OsString::from_wide(&buf)));
        }
        buf.resize(n, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_below_an_own_folder_are_own() {
        let own = PathBuf::from(r"C:\Users\x\AppData\Local\EmberwickOwnTest");
        add_own(&own);
        assert!(is_own(&own.join("models")));
        assert!(is_own(Path::new(
            r"c:\users\x\appdata\local\emberwickowntest\a"
        )));
        assert!(!is_own(&own.join("..").join("Other")));
        assert!(!is_own(
            &own.join("models").join("..").join("..").join("Other")
        ));
        assert!(!is_own(Path::new(
            r"C:\Users\x\AppData\Local\EmberwickOwnTest2"
        )));
    }
}
