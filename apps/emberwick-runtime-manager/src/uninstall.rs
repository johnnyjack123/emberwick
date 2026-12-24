//! Uninstalling a module: what its manifest names, and nothing else. The model files of
//! its packages (with the `.part` of an interrupted download), the package folders once
//! they are empty, and its data folders. A file the user put next to a model stays, and
//! so does its folder.

use std::path::{Path, PathBuf};

use emberwick_core::files::{self, TreeOptions};
use emberwick_core::warn;
use emberwick_models::Package;
use emberwick_models::modules::Module;

#[derive(Debug, Default)]
pub struct Removed {
    pub files: u64,
    pub bytes: u64,
    pub problems: Vec<String>,
}

/// The module `index` keeps its folder: the runtime may hold it open, so only what is in it
/// goes (the registry of folders and one database per folder).
const KEEPS_FOLDER: &str = "index";

pub fn remove_module(module: &Module, models_dir: &Path, data_dir: &Path) -> Removed {
    let mut r = Removed::default();
    for pkg in module.packages.iter().filter_map(|id| Package::by_id(id)) {
        remove_package(pkg, models_dir, &mut r);
    }
    for dir in module.data_dirs(data_dir) {
        remove_data(&dir, module.id == KEEPS_FOLDER, &mut r);
    }
    r
}

fn remove_package(pkg: &Package, models_dir: &Path, r: &mut Removed) {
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

fn remove_data(dir: &Path, keep_folder: bool, r: &mut Removed) {
    let opts = TreeOptions {
        contents_only: keep_folder,
        missing_ok: true,
        permanent: true,
        // The runtime creates these folders without the ownership marker. The guard of
        // the manager may delete only inside them, so the marker would add nothing.
        require_marker: Some(false),
        ..TreeOptions::default()
    };
    match files::delete_tree(dir, opts) {
        Ok(stats) => {
            r.files += stats.files;
            r.bytes += stats.bytes;
        }
        Err(e) => r.problems.push(format!("{}: {e}", dir.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::files::TestDir;

    fn put(path: &Path, bytes: &[u8]) {
        files::create_dirs(path.parent().unwrap()).unwrap();
        files::write(path, bytes).unwrap();
    }

    #[test]
    fn uninstalling_removes_only_what_the_manifest_names() {
        files::init_for_tests();
        let tmp = TestDir::new("manager-uninstall");
        let models = tmp.join("models");
        let data = tmp.join("data");
        let ocr = Module::by_id("ocr").unwrap();
        let stt = Module::by_id("stt").unwrap();
        let pkg = Package::by_id("ocr").unwrap();
        for f in pkg.files {
            put(&f.path(&models), b"model");
        }
        // An interrupted download, and something the user put next to the models.
        let mut part = pkg.files[0].path(&models).into_os_string();
        part.push(".part");
        put(Path::new(&part), b"half");
        let own = models.join("ocr").join("meine-notiz.txt");
        put(&own, b"mine");
        // Another module's model and data, and the index.
        let vad = Package::by_id("vad").unwrap().files[0].path(&models);
        put(&vad, b"vad");
        put(&data.join("modules").join("ocr").join("cache.bin"), b"c");
        put(&data.join("modules").join("stt").join("cache.bin"), b"s");
        put(&data.join("index").join("folders.json"), b"{}");

        let r = remove_module(ocr, &models, &data);
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        // The model files and the part, then the data (folders made here carry the
        // ownership marker, which counts as well).
        assert!(r.files > pkg.files.len() as u64 + 1, "{r:?}");
        for f in pkg.files {
            assert!(!files::exists(f.path(&models)).unwrap());
        }
        assert!(!files::exists(Path::new(&part)).unwrap());
        // The package's own subfolders went; the folder with the user's file stays.
        assert!(!files::exists(models.join("ocr").join("PP-OCRv5_mobile_det_onnx")).unwrap());
        assert!(files::exists(&own).unwrap());
        assert!(files::exists(&vad).unwrap());
        assert!(!files::exists(data.join("modules").join("ocr")).unwrap());
        assert!(files::exists(data.join("modules").join("stt").join("cache.bin")).unwrap());
        assert!(files::exists(data.join("index").join("folders.json")).unwrap());

        // Speech recognition: its packages, even the ones not in use, and its data.
        let r = remove_module(stt, &models, &data);
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert!(!files::exists(&vad).unwrap());
        assert!(!files::exists(models.join("stt")).unwrap());
        assert!(!files::exists(data.join("modules").join("stt")).unwrap());
        assert!(files::exists(&own).unwrap());
    }

    #[test]
    fn the_index_keeps_its_folder_and_nothing_is_missing_twice() {
        files::init_for_tests();
        let tmp = TestDir::new("manager-uninstall-index");
        let models = tmp.join("models");
        let data = tmp.join("data");
        files::create_dirs(&models).unwrap();
        let index = data.join("index");
        put(&index.join("folders.json"), b"{}");
        put(&index.join("78420129c992db41.db"), b"db");
        put(&data.join("history").join("history.db"), b"h");
        let r = remove_module(Module::by_id("index").unwrap(), &models, &data);
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert!(r.files >= 2, "{r:?}");
        assert!(files::is_dir(&index));
        assert!(files::list_dir(&index).unwrap().is_empty());
        assert!(files::exists(data.join("history").join("history.db")).unwrap());
        // Nothing there any more: no problem either.
        let r = remove_module(Module::by_id("embed").unwrap(), &models, &data);
        assert!(r.problems.is_empty() && r.files == 0, "{r:?}");
    }
}
