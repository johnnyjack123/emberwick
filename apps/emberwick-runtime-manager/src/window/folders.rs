//! The folders on the module pages Notizsuche and Fotosuche: one folder of
//! `runtime.approvals.list` shows on each page whose content a program may read there.

use super::*;

/// What a folder is shared for: `Notes` on the note search, `Photos` on the photo search.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Notes,
    Photos,
}

impl Kind {
    fn content(self) -> &'static str {
        match self {
            Kind::Notes => "notes",
            Kind::Photos => "photos",
        }
    }

    fn parse(kind: &str) -> Kind {
        if kind == "photos" { Kind::Photos } else { Kind::Notes }
    }
}

/// The programs that may read `kind` in folder `f`.
fn readers(f: &Value, kind: Kind) -> Vec<&Value> {
    f["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| approval_content(a).iter().any(|c| c == kind.content()))
        .collect()
}

/// Shows the folders of both pages; true while one of them syncs.
pub fn show(notes: &VecModel<IndexRow>, photos: &VecModel<IndexRow>, folders: &[Value]) -> bool {
    let rows = |kind: Kind| -> Vec<IndexRow> {
        folders
            .iter()
            .filter(|f| !readers(f, kind).is_empty())
            .map(|f| row(f, kind))
            .collect()
    };
    let (n, p) = (rows(Kind::Notes), rows(Kind::Photos));
    let syncing = n.iter().chain(&p).any(|r| r.syncing);
    rows::update_eq(notes, n);
    rows::update_eq(photos, p);
    syncing
}

pub fn row(f: &Value, kind: Kind) -> IndexRow {
    let state = f["state"].as_str().unwrap_or("new");
    let n = |k: &str| f[k].as_u64().unwrap_or(0);
    let (status, tone) = match state {
        "ready" => (tr!("Aktuell", "Up to date"), GOOD),
        "syncing" => (tr!("Wird abgeglichen", "Syncing"), ACCENT),
        "queued" => (tr!("Wartet auf Abgleich", "Waiting to sync"), ACCENT),
        "pending" => (
            tr!(
                "Wartet auf Netzteil oder Modell",
                "Waiting for power or model"
            ),
            CAUTION,
        ),
        _ => (tr!("Noch nicht abgeglichen", "Not synced yet"), NEUTRAL),
    };
    let mut details = Vec::new();
    match kind {
        Kind::Notes => {
            details.push(tr!("{n} Notizen", "{n} notes", n = format::count(n("files"))));
            details.push(tr!(
                "{n} Abschnitte",
                "{n} sections",
                n = format::count(n("chunks"))
            ));
            if n("pending_chunks") > 0 {
                details.push(tr!(
                    "{n} Abschnitte warten",
                    "{n} sections waiting",
                    n = format::count(n("pending_chunks"))
                ));
            }
        }
        Kind::Photos => {
            let photos = &f["photos"];
            let p = |k: &str| photos[k].as_u64().unwrap_or(0);
            details.push(tr!("{n} Fotos", "{n} photos", n = format::count(p("embedded"))));
            let skipped: u64 = photos["skipped"]
                .as_object()
                .map_or(0, |o| o.values().filter_map(Value::as_u64).sum());
            if skipped > 0 {
                details.push(tr!(
                    "{n} übersprungen",
                    "{n} skipped",
                    n = format::count(skipped)
                ));
            }
            if p("pending") > 0 {
                details.push(tr!(
                    "{n} Fotos warten",
                    "{n} photos waiting",
                    n = format::count(p("pending"))
                ));
            }
        }
    }
    // One database holds both; it shows with the notes, or alone with the photos.
    if let Some(bytes) = f["db_bytes"].as_u64()
        && (kind == Kind::Notes || readers(f, Kind::Notes).is_empty())
    {
        details.push(human_size(bytes));
    }
    let synced = match kind {
        Kind::Notes => f["synced_at"].as_i64(),
        Kind::Photos => f["photos"]["synced_at"].as_i64().or(f["synced_at"].as_i64()),
    };
    details.push(match synced {
        Some(ms) => tr!(
            "zuletzt abgeglichen {when}",
            "last synced {when}",
            when = format::when(ms)
        ),
        None => tr!("noch nie abgeglichen", "never synced").to_string(),
    });
    let apps: Vec<String> = readers(f, kind)
        .iter()
        .map(|a| format::app_name(a["name"].as_str().unwrap_or_default()))
        .collect();
    let sync = &f["sync"];
    let progress = match (sync["done"].as_f64(), sync["total"].as_f64()) {
        (Some(d), Some(t)) if t > 0.0 => (d / t) as f32,
        _ => 0.0,
    };
    IndexRow {
        index: f["index"].as_str().unwrap_or_default().into(),
        path: f["path"].as_str().unwrap_or_default().into(),
        status: status.into(),
        tone,
        details: details.join(" · ").into(),
        apps: tr!(
            "Programme: {apps}",
            "Programs: {apps}",
            apps = apps.join(", ")
        )
        .into(),
        syncing: matches!(state, "syncing" | "queued"),
        progress,
    }
}

/// "Alle abgleichen": every folder of the page, one request each.
pub fn sync_all(ui: &ManagerWindow, kind: &str) {
    let model = with(|c| match Kind::parse(kind) {
        Kind::Notes => c.notes.clone(),
        Kind::Photos => c.photos.clone(),
    });
    let Some(model) = model else { return };
    for row in model.iter().filter(|r| !r.syncing) {
        sync(ui, &row.index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_shows_on_the_page_of_what_it_is_shared_for() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let notes = json!({"name": "obsidian", "exe": "o.exe"});
        let photos = json!({"name": "emberwick", "exe": "e.exe", "content": ["photos"]});
        let f = json!({
            "index": "x", "path": r"C:\Bilder", "state": "ready", "files": 12, "chunks": 30,
            "db_bytes": 2_000_000, "synced_at": 1,
            "photos": {"embedded": 40, "pending": 2, "skipped": {"heic_codec": 3}},
            "apps": [notes, photos],
        });
        assert_eq!(readers(&f, Kind::Notes).len(), 1);
        assert_eq!(readers(&f, Kind::Photos).len(), 1);
        let n = row(&f, Kind::Notes);
        assert!(n.details.contains("12 Notizen") && !n.details.contains("Fotos"), "{}", n.details);
        assert_eq!(n.apps, "Programme: obsidian");
        let p = row(&f, Kind::Photos);
        assert!(p.details.contains("40 Fotos") && p.details.contains("3 übersprungen"), "{}", p.details);
        assert!(p.details.contains("2 Fotos warten") && !p.details.contains("MB"), "{}", p.details);
        // Our own program under the name the user knows.
        assert_eq!(p.apps, format!("Programme: {}", app::DISPLAY_NAME));
    }
}
