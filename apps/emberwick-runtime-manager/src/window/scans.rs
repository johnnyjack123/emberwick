//! Package scans of one pass over the pages: a package that several rows name is looked
//! at on disk once, not once per row (the overview alone named most packages four times).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use emberwick_core::config::Config;
use emberwick_models::modules::Module;
use emberwick_models::{Package, Scan, State};

pub struct Scans {
    dir: PathBuf,
    seen: RefCell<HashMap<&'static str, Scan>>,
}

impl Scans {
    pub fn new(dir: PathBuf) -> Scans {
        Scans {
            dir,
            seen: RefCell::new(HashMap::new()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn of(&self, p: &'static Package) -> Scan {
        self.seen
            .borrow_mut()
            .entry(p.id)
            .or_insert_with(|| p.scan(&self.dir))
            .clone()
    }

    /// [`Module::missing`] from these scans: the required packages that are not complete.
    pub fn missing(&self, m: &Module, cfg: &Config) -> Vec<&'static Package> {
        (m.required)(cfg)
            .into_iter()
            .filter_map(Package::by_id)
            .filter(|p| self.of(p).state != State::Complete)
            .collect()
    }
}

/// The page Models asks the same scans.
impl emberwick_models::groups::Disk for Scans {
    fn scan(&self, p: &'static Package) -> Scan {
        self.of(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_models::modules::MODULES;

    #[test]
    fn the_memo_says_what_the_module_says() {
        let dir = emberwick_core::files::TestDir::new("manager-scans");
        let cfg = Config::default();
        let scans = Scans::new(dir.path().to_path_buf());
        for m in MODULES {
            let direct: Vec<&str> = m.missing(&cfg, dir.path()).iter().map(|(p, _)| p.id).collect();
            let memo: Vec<&str> = scans.missing(m, &cfg).iter().map(|p| p.id).collect();
            assert_eq!(direct, memo, "{}", m.id);
        }
    }
}
