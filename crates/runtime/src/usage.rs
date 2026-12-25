//! Which programs called which modules since the runtime started, for the page Programs
//! of the runtime manager (`runtime.status`, `programs`). Only in memory: the runtime
//! ends a few seconds after its last client, and a record on disk of what each program
//! did is more than the page needs.

use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use emberwick_models::modules::MODULES;

use super::index::registry::App;

/// Enough for every program on a machine; the oldest goes first.
const MAX_PROGRAMS: usize = 64;

struct Entry {
    app: App,
    /// Module ids, the most recent first.
    modules: Vec<&'static str>,
    last_ms: u64,
}

#[derive(Default)]
pub struct Usage {
    entries: Mutex<Vec<Entry>>,
}

/// The module a method belongs to, from the manifests; `None` for the runtime's own
/// methods (`runtime.*`).
pub fn module_of(method: &str) -> Option<&'static str> {
    MODULES
        .iter()
        .find(|m| m.methods.contains(&method))
        .map(|m| m.id)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Usage {
    /// `app` called a method of `module`, refused or not: it is the program's intent that
    /// the page shows.
    pub fn record(&self, app: App, module: &'static str) {
        self.record_at(app, module, now_ms());
    }

    fn record_at(&self, app: App, module: &'static str, ms: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let i = match entries.iter().position(|e| e.app.same(&app)) {
            Some(i) => i,
            None => {
                if entries.len() >= MAX_PROGRAMS
                    && let Some(oldest) = (0..entries.len()).min_by_key(|&i| entries[i].last_ms)
                {
                    entries.swap_remove(oldest);
                }
                entries.push(Entry {
                    app,
                    modules: Vec::new(),
                    last_ms: ms,
                });
                entries.len() - 1
            }
        };
        let e = &mut entries[i];
        e.last_ms = ms;
        e.modules.retain(|m| *m != module);
        e.modules.insert(0, module);
    }

    /// `[{"name","exe","dir","modules","last_ms","connected"}]`, the most recent first;
    /// `connected` says whether one of `open` is the same program.
    pub fn to_json(&self, open: &[App]) -> Value {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let mut order: Vec<&Entry> = entries.iter().collect();
        order.sort_by_key(|e| std::cmp::Reverse(e.last_ms));
        Value::Array(
            order
                .into_iter()
                .map(|e| {
                    let mut v = e.app.to_json();
                    v["modules"] = json!(e.modules);
                    v["last_ms"] = json!(e.last_ms);
                    v["connected"] = json!(open.iter().any(|a| a.same(&e.app)));
                    v
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, exe: &str) -> App {
        App {
            name: name.into(),
            exe: exe.into(),
        }
    }

    #[test]
    fn methods_belong_to_the_module_that_lists_them() {
        assert_eq!(module_of("ocr.recognize"), Some("ocr"));
        assert_eq!(module_of("wakeword.take_audio"), Some("wakeword"));
        assert_eq!(module_of("index.search"), Some("index"));
        assert_eq!(module_of("photos.tags"), Some("photos"));
        assert_eq!(module_of("tts.voices"), Some("tts"));
        assert_eq!(module_of("runtime.status"), None);
        assert_eq!(module_of("runtime.wakeword.list"), None);
        assert_eq!(module_of("ocr"), None);
    }

    #[test]
    fn each_program_lists_its_modules_most_recent_first() {
        let u = Usage::default();
        let assistant = app("Emberwick", r"C:\Programme\Emberwick\emberwick.exe");
        // The launcher is the same program: same name, same folder.
        let launcher = app("emberwick", r"C:\Programme\Emberwick\emberwick-app.exe");
        let plugin = app("obsidian-emberwick", r"C:\Obsidian\Obsidian.exe");
        u.record_at(assistant.clone(), "wakeword", 1_000);
        u.record_at(plugin.clone(), "index", 2_000);
        u.record_at(launcher, "tts", 3_000);
        u.record_at(assistant.clone(), "wakeword", 4_000);
        let v = u.to_json(std::slice::from_ref(&plugin));
        assert_eq!(v.as_array().unwrap().len(), 2);
        assert_eq!(v[0]["name"], "Emberwick");
        assert_eq!(v[0]["dir"], r"C:\Programme\Emberwick");
        assert_eq!(v[0]["modules"], json!(["wakeword", "tts"]));
        assert_eq!(v[0]["last_ms"], 4_000);
        assert_eq!(v[0]["connected"], false);
        assert_eq!(v[1]["modules"], json!(["index"]));
        assert_eq!(v[1]["connected"], true);
    }

    #[test]
    fn the_list_stays_small() {
        let u = Usage::default();
        for i in 0..(MAX_PROGRAMS as u64 + 5) {
            u.record_at(app(&format!("p{i}"), &format!(r"C:\p{i}\p.exe")), "ocr", i);
        }
        let v = u.to_json(&[]);
        assert_eq!(v.as_array().unwrap().len(), MAX_PROGRAMS);
        assert_eq!(v[0]["name"], format!("p{}", MAX_PROGRAMS + 4));
        assert!(v.as_array().unwrap().iter().all(|p| p["name"] != "p0"));
    }
}
