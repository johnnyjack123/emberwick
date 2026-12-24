//! Indexed folders and the programs each one is approved for, in
//! `index\folders.json` of the runtime's data folder.
//!
//! A folder is indexed once, however many programs use it; each program sees only
//! the folders approved for it. A program is the name it gives in `runtime.hello`
//! plus the folder of its executable: scripts share an interpreter, so the name tells
//! them apart, and a program elsewhere cannot claim another's approval by borrowing its
//! name. The folder rather than the executable lets one product with several programs
//! (Emberwick's app and its launcher) share what the user approved once.
//!
//! An approval names what the program may read in the folder: notes, photos or both
//! ([`Content`]); the user is asked again before a program gets more. Approvals
//! written before photos existed are for notes.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use emberwick_core::files;

/// A client program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// From `runtime.hello` (`client`), without the version; may be empty.
    pub name: String,
    /// Full path of the client's executable, from the pipe. Kept for display; the
    /// identity is its folder ([`App::dir`]).
    pub exe: String,
}

impl App {
    /// The same program: the same name, and an executable in the same folder.
    pub fn same(&self, other: &App) -> bool {
        self.name.eq_ignore_ascii_case(&other.name) && same_path(&self.dir(), &other.dir())
    }

    /// Folder of the executable; empty if the executable is unknown.
    pub fn dir(&self) -> String {
        Path::new(&self.exe)
            .parent()
            .map(|d| d.display().to_string())
            .unwrap_or_default()
    }

    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "exe": self.exe, "dir": self.dir() })
    }

    /// `dir` is derived from `exe`, never taken from outside.
    pub fn from_json(v: &Value) -> Option<App> {
        Some(App {
            name: v.get("name")?.as_str()?.to_string(),
            exe: v.get("exe")?.as_str()?.to_string(),
        })
    }
}

/// What a program may read in a shared folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Content {
    /// `.md`, `.markdown` and `.txt` files.
    Notes,
    /// Images (`photos::decode::EXTENSIONS`).
    Photos,
}

impl Content {
    pub const ALL: [Content; 2] = [Content::Notes, Content::Photos];

    pub fn as_str(self) -> &'static str {
        match self {
            Content::Notes => "notes",
            Content::Photos => "photos",
        }
    }

    pub fn parse(s: &str) -> Option<Content> {
        Content::ALL.into_iter().find(|c| c.as_str() == s)
    }

    pub fn list_json(list: &[Content]) -> Value {
        json!(list.iter().map(|c| c.as_str()).collect::<Vec<_>>())
    }
}

/// How an approval came about.
pub const VIA_CONSENT: &str = "consent";
pub const VIA_DEV: &str = "dev-auto-approve";

#[derive(Clone, Debug)]
pub struct Approval {
    pub app: App,
    pub approved_ms: i64,
    pub via: String,
    /// Sorted, never empty.
    pub content: Vec<Content>,
}

#[derive(Clone, Debug)]
pub struct Folder {
    /// Stable: derived from the path, also the database's file name.
    pub id: String,
    pub path: PathBuf,
    pub added_ms: i64,
    pub apps: Vec<Approval>,
}

impl Folder {
    /// For anything: the folder is the program's to list, sync and give up.
    pub fn approved_for(&self, app: &App) -> bool {
        self.apps.iter().any(|a| a.app.same(app))
    }

    /// What `app` may read here; empty if nothing.
    pub fn content_for(&self, app: &App) -> Vec<Content> {
        self.apps
            .iter()
            .find(|a| a.app.same(app))
            .map(|a| a.content.clone())
            .unwrap_or_default()
    }

    pub fn allows(&self, app: &App, c: Content) -> bool {
        self.content_for(app).contains(&c)
    }

    /// What any program may read here: what the sync indexes.
    pub fn content(&self) -> Vec<Content> {
        let mut all: Vec<Content> = self.apps.iter().flat_map(|a| a.content.iter().copied()).collect();
        all.sort();
        all.dedup();
        all
    }
}

/// Case-insensitive comparison of Windows paths in their long form.
pub fn same_path(a: &str, b: &str) -> bool {
    normalize(Path::new(a)) == normalize(Path::new(b))
}

/// The form paths are compared in: long names, lower case, no trailing separator.
pub fn normalize(path: &Path) -> String {
    let long = files::long_path(path);
    let s = long.to_string_lossy().replace('/', "\\").to_lowercase();
    let s = s.trim_end_matches('\\');
    // `C:` alone means the current folder of that drive; keep the root's separator.
    if s.ends_with(':') { format!("{s}\\") } else { s.to_string() }
}

/// `inner` is `outer` or below it.
pub fn is_within(inner: &Path, outer: &Path) -> bool {
    let (i, o) = (normalize(inner), normalize(outer));
    i == o || i.starts_with(&format!("{}\\", o.trim_end_matches('\\')))
}

pub fn folder_id(path: &Path) -> String {
    let digest = Sha256::digest(normalize(path).as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Registry {
    file: PathBuf,
    pub folders: Vec<Folder>,
}

/// What [`Registry::revoke`] did.
#[derive(Debug, PartialEq, Eq)]
pub struct Revoked {
    /// Approvals taken back.
    pub approvals: usize,
    /// No program was left, so the folder is no longer indexed.
    pub folder_removed: bool,
}

impl Registry {
    pub const FILE: &'static str = "folders.json";

    /// Reads `<index_dir>\folders.json`; a missing or unreadable file is an empty registry.
    pub fn load(index_dir: &Path) -> Registry {
        let file = index_dir.join(Self::FILE);
        let mut r = Registry {
            file,
            folders: Vec::new(),
        };
        let Ok(text) = files::read_to_string(&r.file) else {
            return r;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            emberwick_core::warn!("{} ist beschädigt und wird ersetzt", r.file.display());
            return r;
        };
        for f in v["folders"].as_array().into_iter().flatten() {
            let (Some(id), Some(path)) = (f["id"].as_str(), f["path"].as_str()) else {
                continue;
            };
            let apps = f["apps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| {
                    let mut content: Vec<Content> = a["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c.as_str().and_then(Content::parse))
                        .collect();
                    content.sort();
                    content.dedup();
                    if content.is_empty() {
                        content.push(Content::Notes);
                    }
                    Some(Approval {
                        app: App::from_json(&a["app"])?,
                        approved_ms: a["approved_ms"].as_i64().unwrap_or(0),
                        via: a["via"].as_str().unwrap_or(VIA_CONSENT).to_string(),
                        content,
                    })
                })
                .collect();
            r.folders.push(Folder {
                id: id.to_string(),
                path: PathBuf::from(path),
                added_ms: f["added_ms"].as_i64().unwrap_or(0),
                apps,
            });
        }
        r
    }

    pub fn save(&self) -> Result<(), String> {
        let folders: Vec<Value> = self
            .folders
            .iter()
            .map(|f| {
                json!({
                    "id": f.id,
                    "path": f.path.display().to_string(),
                    "added_ms": f.added_ms,
                    "apps": f.apps.iter().map(|a| json!({
                        "app": a.app.to_json(),
                        "approved_ms": a.approved_ms,
                        "via": a.via,
                        "content": Content::list_json(&a.content),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let text = serde_json::to_string_pretty(&json!({ "version": 1, "folders": folders }))
            .map_err(|e| e.to_string())?;
        if let Some(dir) = self.file.parent() {
            files::create_dirs(dir).map_err(|e| e.to_string())?;
        }
        files::write(&self.file, text).map_err(|e| e.to_string())
    }

    pub fn by_id(&self, id: &str) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id == id)
    }

    pub fn by_path(&self, path: &Path) -> Option<&Folder> {
        let n = normalize(path);
        self.folders.iter().find(|f| normalize(&f.path) == n)
    }

    pub fn for_app(&self, app: &App) -> Vec<&Folder> {
        self.folders.iter().filter(|f| f.approved_for(app)).collect()
    }

    /// Approves `path` for `app`'s notes, adding the folder if it is new. Returns the
    /// folder and whether the folder was new.
    pub fn approve(&mut self, path: &Path, app: &App, via: &str, now_ms: i64) -> (Folder, bool) {
        self.approve_content(path, app, via, now_ms, Content::Notes)
    }

    /// Approves `content` of `path` for `app`, in addition to what it may read already.
    pub fn approve_content(&mut self, path: &Path, app: &App, via: &str, now_ms: i64, content: Content) -> (Folder, bool) {
        let n = normalize(path);
        let pos = match self.folders.iter().position(|f| normalize(&f.path) == n) {
            Some(i) => i,
            None => {
                self.folders.push(Folder {
                    id: folder_id(path),
                    path: path.to_path_buf(),
                    added_ms: now_ms,
                    apps: Vec::new(),
                });
                self.folders.len() - 1
            }
        };
        let created = self.folders[pos].apps.is_empty();
        let f = &mut self.folders[pos];
        match f.apps.iter_mut().find(|a| a.app.same(app)) {
            Some(a) if !a.content.contains(&content) => {
                a.content.push(content);
                a.content.sort();
            }
            Some(_) => {}
            None => f.apps.push(Approval {
                app: app.clone(),
                approved_ms: now_ms,
                via: via.to_string(),
                content: vec![content],
            }),
        }
        (f.clone(), created)
    }

    /// Takes back `app`'s approval of the folder `id`, or every approval if `app` is
    /// `None`. A folder no program uses any more is dropped.
    pub fn revoke(&mut self, id: &str, app: Option<&App>) -> Option<Revoked> {
        self.revoke_content(id, app, None)
    }

    /// Like [`Registry::revoke`], for one kind of content only if `content` is given;
    /// an approval left with nothing is taken back.
    pub fn revoke_content(&mut self, id: &str, app: Option<&App>, content: Option<Content>) -> Option<Revoked> {
        let pos = self.folders.iter().position(|f| f.id == id)?;
        let f = &mut self.folders[pos];
        let before = f.apps.len();
        if let Some(c) = content {
            for a in f.apps.iter_mut().filter(|a| app.is_none_or(|app| a.app.same(app))) {
                a.content.retain(|x| *x != c);
            }
            f.apps.retain(|a| !a.content.is_empty());
        } else {
            match app {
                Some(app) => f.apps.retain(|a| !a.app.same(app)),
                None => f.apps.clear(),
            }
        }
        let approvals = before - f.apps.len();
        let folder_removed = f.apps.is_empty();
        if folder_removed {
            self.folders.remove(pos);
        }
        Some(Revoked {
            approvals,
            folder_removed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::files::TestDir;

    fn app(name: &str, exe: &str) -> App {
        App {
            name: name.into(),
            exe: exe.into(),
        }
    }

    #[test]
    fn approvals_are_per_program_and_survive_a_restart() {
        let dir = TestDir::new("registry");
        let vault = dir.join("Tresor");
        files::create_dirs(&vault).unwrap();
        let obsidian = app("Obsidian", r"C:\Programme\Obsidian\Obsidian.exe");
        let script = app("mein-skript", r"C:\Python\python.exe");
        let mut r = Registry::load(dir.path());
        assert!(r.folders.is_empty());
        let (f, created) = r.approve(&vault, &obsidian, VIA_CONSENT, 1);
        assert!(created);
        assert_eq!(f.id, folder_id(&vault));
        assert_eq!(f.id.len(), 16);
        // Same folder, spelled differently: no second index.
        let spelled = PathBuf::from(format!("{}\\", vault.display().to_string().to_uppercase()));
        let (g, created) = r.approve(&spelled, &script, VIA_DEV, 2);
        assert!(!created);
        assert_eq!(g.id, f.id);
        assert_eq!(r.folders.len(), 1);
        r.save().unwrap();

        let mut r = Registry::load(dir.path());
        let f = r.by_id(&f.id).unwrap().clone();
        assert!(f.approved_for(&obsidian) && f.approved_for(&script));
        assert_eq!(f.apps[1].via, VIA_DEV);
        // The name alone does not make a program elsewhere the same one.
        assert!(!f.approved_for(&app("Obsidian", r"C:\Temp\fake.exe")));
        assert!(!f.approved_for(&app("anderes-skript", r"C:\Python\python.exe")));
        assert!(f.approved_for(&app("obsidian", r"c:\programme\obsidian\OBSIDIAN.EXE")));
        assert_eq!(r.for_app(&script).len(), 1);

        let rev = r.revoke(&f.id, Some(&obsidian)).unwrap();
        assert_eq!(rev, Revoked { approvals: 1, folder_removed: false });
        assert!(r.for_app(&obsidian).is_empty());
        let rev = r.revoke(&f.id, Some(&script)).unwrap();
        assert!(rev.folder_removed, "no program left");
        assert!(r.folders.is_empty());
        assert!(r.revoke(&f.id, None).is_none());
    }

    #[test]
    fn programs_in_one_folder_with_one_name_share_approvals() {
        let dir = TestDir::new("registry-identity");
        let vault = dir.join("Notizen");
        files::create_dirs(&vault).unwrap();
        let client = app("Emberwick", r"C:\Programme\Emberwick\emberwick-app.exe");
        let mut r = Registry::load(dir.path());
        r.approve(&vault, &client, VIA_CONSENT, 1);
        let f = r.by_path(&vault).unwrap().clone();
        // The launcher next to the app sends the same name: the same program.
        let launcher = app("emberwick", r"c:\programme\emberwick\EMBERWICK.EXE");
        assert!(f.approved_for(&launcher));
        assert_eq!(r.for_app(&launcher).len(), 1);
        // Approving it again adds nothing; the stored exe stays the first one's.
        let (g, created) = r.approve(&vault, &launcher, VIA_CONSENT, 2);
        assert!(!created);
        assert_eq!(g.apps.len(), 1);
        assert_eq!(g.apps[0].app.exe, client.exe);
        // Another folder or another name is another program.
        assert!(!f.approved_for(&app("Emberwick", r"C:\Kopie\Emberwick\emberwick.exe")));
        assert!(!f.approved_for(&app("Emberwick", r"C:\Programme\emberwick.exe")));
        assert!(!f.approved_for(&app("anderes-programm", r"C:\Programme\Emberwick\emberwick.exe")));
        // The JSON names exe and folder; a folder from outside is ignored.
        let v = client.to_json();
        assert_eq!(v["dir"], r"C:\Programme\Emberwick");
        let spoofed = json!({ "name": "Emberwick", "exe": r"C:\Temp\x.exe", "dir": r"C:\Programme\Emberwick" });
        assert!(!App::from_json(&spoofed).unwrap().same(&client));
        // Revoking through the other program's identity takes the shared approval back.
        let rev = r.revoke(&f.id, Some(&launcher)).unwrap();
        assert_eq!(rev, Revoked { approvals: 1, folder_removed: true });
    }

    #[test]
    fn approvals_name_what_a_program_may_read() {
        let dir = TestDir::new("registry-content");
        let photos = dir.join("Bilder");
        files::create_dirs(&photos).unwrap();
        let client = app("Emberwick", r"C:\Programme\Emberwick\emberwick-app.exe");
        let other = app("Galerie", r"C:\Programme\Galerie\galerie.exe");
        let mut r = Registry::load(dir.path());
        let (f, created) = r.approve_content(&photos, &client, VIA_CONSENT, 1, Content::Photos);
        assert!(created);
        assert_eq!(f.content_for(&client), vec![Content::Photos]);
        assert!(f.allows(&client, Content::Photos) && !f.allows(&client, Content::Notes));
        let (f, _) = r.approve(&photos, &client, VIA_CONSENT, 2);
        assert_eq!(f.content_for(&client), vec![Content::Notes, Content::Photos]);
        assert_eq!(f.apps.len(), 1, "one approval, more content");
        r.approve_content(&photos, &other, VIA_CONSENT, 3, Content::Photos);
        r.save().unwrap();

        // Old files without "content" approve notes.
        let text = files::read_to_string(dir.join(Registry::FILE)).unwrap();
        assert!(text.contains("\"photos\""));
        let old = text.replace("\"content\"", "\"ignored\"");
        files::write(dir.join(Registry::FILE), old).unwrap();
        let r2 = Registry::load(dir.path());
        assert_eq!(r2.folders[0].content_for(&client), vec![Content::Notes]);

        let mut r = Registry::load(dir.path());
        let id = r.folders[0].id.clone();
        files::write(dir.join(Registry::FILE), text).unwrap();
        let mut r3 = Registry::load(dir.path());
        assert_eq!(r3.folders[0].content(), vec![Content::Notes, Content::Photos]);
        let rev = r3.revoke_content(&id, Some(&client), Some(Content::Notes)).unwrap();
        assert_eq!(rev, Revoked { approvals: 0, folder_removed: false });
        assert_eq!(r3.folders[0].content_for(&client), vec![Content::Photos]);
        let rev = r3.revoke_content(&id, Some(&client), Some(Content::Photos)).unwrap();
        assert_eq!(rev, Revoked { approvals: 1, folder_removed: false });
        assert!(!r3.folders[0].approved_for(&client));
        assert_eq!(r3.folders[0].content(), vec![Content::Photos], "the other program keeps its photos");
        assert!(r.revoke(&id, None).unwrap().folder_removed);
    }

    #[test]
    fn paths_compare_without_case_and_trailing_separators() {
        assert!(same_path(r"C:\Notizen\", r"c:\notizen"));
        assert!(is_within(Path::new(r"C:\Notizen\Projekte"), Path::new(r"C:\Notizen")));
        assert!(is_within(Path::new(r"C:\Notizen"), Path::new(r"C:\Notizen\")));
        assert!(!is_within(Path::new(r"C:\Notizen2"), Path::new(r"C:\Notizen")));
        assert!(is_within(Path::new(r"C:\Notizen"), Path::new(r"C:\")));
    }
}
