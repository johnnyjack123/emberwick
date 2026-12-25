//! Removing model packages: their files (with the `.part` of an interrupted download) and
//! the package folders once they are empty. A file the user put next to a model stays, and
//! so does its folder.

use std::path::{Path, PathBuf};

use emberwick_core::files;
use emberwick_core::warn;

use crate::Package;

#[derive(Debug, Default)]
pub struct Removed {
    /// Ids of the packages whose files were deleted.
    pub packages: Vec<&'static str>,
    pub files: u64,
    pub bytes: u64,
    pub problems: Vec<String>,
}

/// Removes `pkg` and the requirements nothing else on disk needs ([`crate::removal_plan`]).
pub fn remove(pkg: &'static Package, models_dir: &Path) -> Removed {
    let mut r = Removed::default();
    for p in crate::removal_plan(pkg, models_dir) {
        remove_files(p, models_dir, &mut r);
        r.packages.push(p.id);
    }
    r
}

/// Deletes the files of `pkg` alone, whatever needs them.
pub fn remove_files(pkg: &Package, models_dir: &Path, r: &mut Removed) {
    let mut folders: Vec<PathBuf> = Vec::new();
    for f in pkg.files {
        let path = f.path(models_dir);
        let mut part = path.clone().into_os_string();
        part.push(".part");
        for p in [path.clone(), PathBuf::from(part)] {
            let size = files::metadata(&p).map(|m| m.size).unwrap_or(0);
            match files::delete_file_if_present(&p) {
                Ok(true) => {
                    r.files += 1;
                    r.bytes += size;
                }
                Ok(false) => {}
                Err(e) => r.problems.push(format!("{}: {e}", p.display())),
            }
        }
        // The folders between the file and the models folder, deepest first.
        let mut dir = path.parent();
        while let Some(d) = dir {
            if !d.starts_with(models_dir) || d == models_dir {
                break;
            }
            if !folders.iter().any(|f| f == d) {
                folders.push(d.to_path_buf());
            }
            dir = d.parent();
        }
    }
    folders.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in folders {
        // Only empty ones: what else lies there is not the package's.
        if files::list_dir(&d).is_ok_and(|entries| entries.is_empty())
            && let Err(e) = files::delete_dir(&d)
        {
            warn!("Modellordner {} bleibt: {e}", d.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::State;

    fn install(p: &Package, dir: &Path) {
        for f in p.files {
            let path = f.path(dir);
            files::create_dirs(path.parent().unwrap()).unwrap();
            files::write(&path, vec![0u8; 16]).unwrap();
        }
    }

    #[test]
    fn the_decoder_goes_with_the_last_language() {
        let tmp = files::TestDir::new("models-remove");
        let dir = tmp.join("models");
        let [mimi, de, en] = ["tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"]
            .map(|id| Package::by_id(id).unwrap());
        for p in [mimi, de, en] {
            install(p, &dir);
        }
        let mine = dir.join("tts").join("pocket-de").join("meine-stimme.safetensors");
        files::write(&mine, b"mine").unwrap();

        let r = remove(de, &dir);
        assert_eq!(r.packages, ["tts-pocket-de"]);
        assert_eq!(r.files, de.files.len() as u64, "{r:?}");
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(de.scan(&dir).state, State::Missing);
        assert_ne!(mimi.scan(&dir).state, State::Missing, "English still needs it");
        // The user's file and its folder stay; the empty voices folder goes.
        assert!(files::exists(&mine).unwrap());
        assert!(!files::exists(dir.join("tts").join("pocket-de").join("voices")).unwrap());

        let r = remove(en, &dir);
        assert_eq!(r.packages, ["tts-pocket-en", "tts-pocket-mimi"]);
        assert_eq!(mimi.scan(&dir).state, State::Missing);
        assert!(!files::exists(dir.join("tts").join("pocket-mimi")).unwrap());
    }
}
