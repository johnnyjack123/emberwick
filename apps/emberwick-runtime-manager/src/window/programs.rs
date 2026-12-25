//! Programme: every program with what the user allowed it, folders and wake words
//! together, from `runtime.approvals.list` and `runtime.wakeword.list`.

use slint::{ModelRc, VecModel};

use super::*;
use crate::{FolderRow, ProgramWakeRow};

/// One program: by name and program folder if the runtime names one, else by name and
/// program file. Folder approvals and wake word consents carry the same fields.
pub fn key(a: &Value) -> String {
    let name = a["name"].as_str().unwrap_or_default();
    let dir = a["dir"].as_str().unwrap_or_default();
    let place = if dir.is_empty() {
        a["exe"].as_str().unwrap_or_default().to_string()
    } else {
        dir.to_lowercase()
    };
    format!("{name}\0{place}")
}

/// The program of a folder approval without its date and origin: what
/// `approvals.revoke` takes back.
fn identity(a: &Value) -> Value {
    let mut id = a.clone();
    if let Some(o) = id.as_object_mut() {
        o.remove("approved_ms");
        o.remove("via");
    }
    id
}

#[derive(Default)]
struct Group {
    name: String,
    exes: Vec<String>,
    dir: String,
    folders: Vec<FolderRow>,
    wake: Vec<ProgramWakeRow>,
}

impl Group {
    /// The program's group, made on first sight.
    fn of<'m>(by_app: &'m mut BTreeMap<String, Group>, a: &Value) -> &'m mut Group {
        let g = by_app.entry(key(a)).or_insert_with(|| Group {
            name: a["name"].as_str().unwrap_or_default().to_string(),
            dir: a["dir"].as_str().unwrap_or_default().to_string(),
            ..Group::default()
        });
        g.add_exe(a);
        g
    }

    fn add_exe(&mut self, a: &Value) {
        let exe = a["exe"].as_str().unwrap_or_default();
        if !exe.is_empty() && !self.exes.iter().any(|e| e.eq_ignore_ascii_case(exe)) {
            self.exes.push(exe.to_string());
        }
    }
}

/// The programs in the order of their names; `phrases` is `None` while the wake words are
/// unknown (then only folders show).
pub fn rows(folders: &[Value], phrases: Option<&Value>) -> Vec<ProgramRow> {
    let mut by_app: BTreeMap<String, Group> = BTreeMap::new();
    for f in folders {
        for a in f["apps"].as_array().into_iter().flatten() {
            let content = approval_content(a);
            let what = match (content.iter().any(|c| c == "notes"), content.iter().any(|c| c == "photos")) {
                (true, true) => tr!("Notizen und Fotos", "Notes and photos"),
                (false, true) => tr!("Fotos", "Photos"),
                _ => tr!("Notizen", "Notes"),
            };
            Group::of(&mut by_app, a).folders.push(FolderRow {
                index: f["index"].as_str().unwrap_or_default().into(),
                path: f["path"].as_str().unwrap_or_default().into(),
                since: format!("{what} · {}", wake::since(a)).into(),
                app: identity(a).to_string().into(),
            });
        }
    }
    for p in phrases
        .and_then(|v| v["phrases"].as_array())
        .into_iter()
        .flatten()
    {
        for a in p["apps"].as_array().into_iter().flatten() {
            let (consents, audio) = wake::consents(a);
            Group::of(&mut by_app, a).wake.push(ProgramWakeRow {
                id: p["id"].as_str().unwrap_or_default().into(),
                phrase: p["phrase"].as_str().unwrap_or_default().into(),
                consents: consents.into(),
                since: wake::since(a).into(),
                audio,
                listening: a["listening"] == true,
                app: wake::identity(a).to_string().into(),
            });
        }
    }
    by_app
        .into_values()
        .map(|g| ProgramRow {
            name: format::app_name(&g.name).into(),
            exe: g.exes.join("\n").into(),
            dir: g.dir.into(),
            folders: ModelRc::new(VecModel::from(g.folders)),
            wake: ModelRc::new(VecModel::from(g.wake)),
        })
        .collect()
}

/// Rows hold models, which `==` compares by identity.
pub fn same(a: &ProgramRow, b: &ProgramRow) -> bool {
    (&a.name, &a.exe, &a.dir) == (&b.name, &b.exe, &b.dir)
        && rows::same_rows(&a.folders, &b.folders)
        && rows::same_rows(&a.wake, &b.wake)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_wake_words_group_by_program_and_revoke_what_the_runtime_listed() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let app = |name: &str, exe: &str, dir: Option<&str>| {
            let mut a = json!({"name": name, "exe": exe, "approved_ms": 1, "via": "consent"});
            if let Some(d) = dir {
                a["dir"] = json!(d);
            }
            a
        };
        let folders = vec![
            json!({"index": "a", "path": r"C:\Notizen", "apps": [
                app("Emberwick", r"C:\P\Emberwick\emberwick-app.exe", Some(r"C:\P\Emberwick")),
                app("tool", r"C:\T\tool.exe", None),
            ]}),
            json!({"index": "b", "path": r"D:\Mehr", "apps": [
                app("Emberwick", r"C:\P\Emberwick\emberwick.exe", Some(r"C:\p\emberwick")),
                app("tool", r"C:\T\other.exe", None),
            ]}),
        ];
        let mut listener = app("Emberwick", r"C:\P\Emberwick\emberwick.exe", Some(r"C:\P\Emberwick"));
        listener["consents"] = json!(["notify", "audio"]);
        listener["listening"] = json!(true);
        let mut lamp = app("licht", r"C:\L\licht.exe", Some(r"C:\L"));
        lamp["consents"] = json!(["notify"]);
        let phrases = json!({"phrases": [{"id": "w1", "phrase": "Hey Pilo", "apps": [listener, lamp]}]});

        let rows = rows(&folders, Some(&phrases));
        assert_eq!(
            rows.len(),
            4,
            "one program per folder and name, else per program file"
        );

        let ember = &rows[0];
        assert_eq!(ember.name, "Emberwick");
        assert_eq!(ember.dir, r"C:\P\Emberwick");
        assert_eq!(
            ember.exe,
            "C:\\P\\Emberwick\\emberwick-app.exe\nC:\\P\\Emberwick\\emberwick.exe"
        );
        assert_eq!(ember.folders.row_count(), 2);
        let sent: Value = serde_json::from_str(&ember.folders.row_data(1).unwrap().app).unwrap();
        assert_eq!(
            sent,
            json!({"name": "Emberwick", "exe": r"C:\P\Emberwick\emberwick.exe", "dir": r"C:\p\emberwick"})
        );
        // The wake word of the same program lands on its card, with what it may do.
        let wake = ember.wake.row_data(0).unwrap();
        assert_eq!((wake.phrase.as_str(), wake.audio, wake.listening), ("Hey Pilo", true, true));
        let sent: Value = serde_json::from_str(&wake.app).unwrap();
        assert_eq!(sent, json!({"name": "Emberwick", "exe": r"C:\P\Emberwick\emberwick.exe"}));

        let lamp = &rows[1];
        assert_eq!((lamp.name.as_str(), lamp.folders.row_count(), lamp.wake.row_count()), ("licht", 0, 1));
        let tools: Vec<_> = rows[2..]
            .iter()
            .map(|r| (r.exe.to_string(), r.dir.to_string()))
            .collect();
        assert_eq!(
            tools,
            [
                (r"C:\T\other.exe".to_string(), String::new()),
                (r"C:\T\tool.exe".to_string(), String::new())
            ]
        );
        // Unknown wake words: the folders still show.
        assert_eq!(super::rows(&folders, None).len(), 3);
    }
}
