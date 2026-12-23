//! Fills a scratch history with synthetic German conversations for trying out the
//! client app:
//!
//! ```text
//! set EMBERWICK_DATA_DIR=C:\scratch\emberwick-data
//! cargo run --release -p emberwick-app --example seed-history
//! ```
//!
//! Refuses to run without `EMBERWICK_DATA_DIR`, so it never writes into a real history.

use emberwick_core::time::now_ms;
use emberwick_store::{AttachmentKind, History, MessageStatus, NewMessage, Role, Source};

const DAY: i64 = 86_400_000;

const RICH: &str = r#"# Überblick

Hier ist eine **kurze Zusammenfassung** mit *Betonung*, `Inline-Code` und einem [Link zur Rust-Dokumentation](https://doc.rust-lang.org/std/).

## Schritte

1. Repository klonen
2. Abhängigkeiten installieren
   - Rust 1.100
   - Visual Studio Build Tools
3. `cargo build --release` ausführen

### Aufgaben

- [x] Entwurf schreiben
- [ ] Tests ergänzen
- [ ] ~~Alte API~~ entfernen

> **Hinweis:** Zitate können auch *mehrere* Absätze haben.
>
> > Und verschachtelt sein.

```rust
fn main() {
    let gruß = "Hallo, Welt!";
    println!("{gruß}");
}
```

| Sprache | Typisierung | Speicher |
|:--------|:-----------:|---------:|
| Rust | statisch | ohne GC |
| Python | dynamisch | mit GC |
| Go | statisch | mit GC |

---

Fertig. Fragen? Einfach weiterschreiben."#;

struct Seed {
    title: &'static str,
    source: Source,
    days_ago: i64,
    messages: &'static [(Role, &'static str)],
    attachment: bool,
}

const SEEDS: &[Seed] = &[
    Seed {
        title: "Rust-Projekt einrichten",
        source: Source::Assist,
        days_ago: 0,
        messages: &[
            (Role::User, "Wie richte ich ein neues Rust-Projekt ein?\n\nBitte mit Beispiel."),
            (Role::Assistant, RICH),
        ],
        attachment: false,
    },
    Seed {
        title: "Was steht auf diesem Schild?",
        source: Source::Circle,
        days_ago: 0,
        messages: &[
            (Role::User, "Was bedeutet der markierte Text?"),
            (Role::Assistant, "Auf dem Schild steht **„Durchfahrt verboten“**. Es gilt für alle Fahrzeuge, ausgenommen *Anlieger*."),
        ],
        attachment: true,
    },
    Seed {
        title: "Rezept für Zimtsterne",
        source: Source::Assist,
        days_ago: 1,
        messages: &[
            (Role::User, "Ich brauche ein einfaches Rezept für Zimtsterne."),
            (Role::Assistant, "## Zutaten\n\n- 3 Eiweiß\n- 250 g Puderzucker\n- 1 TL Zimt\n- 400 g gemahlene Mandeln\n\n## Zubereitung\n\n1. Eiweiß steif schlagen, Puderzucker einrieseln lassen.\n2. Etwa 4 EL für die Glasur abnehmen.\n3. Zimt und Mandeln unterheben, Teig **1 Stunde kühlen**.\n4. Ausrollen, ausstechen, bestreichen und bei 150 °C etwa 10 Minuten backen."),
            (Role::User, "Kann ich die Mandeln durch Haselnüsse ersetzen?"),
            (Role::Assistant, "Ja, das geht. Die Sterne werden etwas *kräftiger* im Geschmack und dunkler."),
        ],
        attachment: false,
    },
    Seed {
        title: "Excel-Formel für Monatssummen",
        source: Source::Assist,
        days_ago: 3,
        messages: &[
            (Role::User, "Wie summiere ich alle Beträge eines Monats in Excel?"),
            (Role::Assistant, "Mit `SUMMEWENNS`:\n\n```\n=SUMMEWENNS(C:C; A:A; \">=\"&DATUM(2026;12;1); A:A; \"<\"&DATUM(2027;1;1))\n```\n\nSpalte **A** enthält das Datum, Spalte **C** den Betrag."),
        ],
        attachment: false,
    },
    Seed {
        title: "Fehlermeldung beim Kompilieren",
        source: Source::Circle,
        days_ago: 5,
        messages: &[
            (Role::User, "error[E0502]: cannot borrow `v` as mutable because it is also borrowed as immutable"),
            (Role::Assistant, "Der Fehler bedeutet, dass eine **gemeinsame Referenz** noch lebt, während du eine *veränderliche* brauchst.\n\n```rust\nlet first = &v[0];\nv.push(4); // Fehler: `first` wird unten noch benutzt\nprintln!(\"{first}\");\n```\n\nLösung: den Wert vorher kopieren, z. B. `let first = v[0];`."),
        ],
        attachment: true,
    },
    Seed {
        title: "Urlaubsplanung Südtirol",
        source: Source::Assist,
        days_ago: 12,
        messages: &[
            (Role::User, "Welche Wanderungen in Südtirol sind für Familien geeignet?"),
            (Role::Assistant, "Einige Vorschläge:\n\n| Tour | Dauer | Höhenmeter |\n|---|---:|---:|\n| Seiser Alm Rundweg | 2 h | 150 |\n| Pragser Wildsee | 1,5 h | 50 |\n| Drei Zinnen Hütte | 3 h | 400 |\n\n> Tipp: Früh starten, im Sommer sind die Parkplätze schnell voll."),
        ],
        attachment: false,
    },
    Seed {
        title: "Abgebrochene Antwort",
        source: Source::Assist,
        days_ago: 20,
        messages: &[
            (Role::User, "Erkläre mir die Relativitätstheorie in drei Sätzen."),
            (Role::Assistant, "Die spezielle Relativitätstheorie besagt, dass"),
        ],
        attachment: false,
    },
    Seed {
        title: "Brief an die Hausverwaltung",
        source: Source::Assist,
        days_ago: 45,
        messages: &[
            (Role::User, "Formuliere einen kurzen Brief wegen der defekten Heizung."),
            (Role::Assistant, "Sehr geehrte Damen und Herren,\n\nseit dem **3. November** funktioniert die Heizung in meiner Wohnung nicht mehr. Ich bitte Sie, die Reparatur bis spätestens *Ende der Woche* zu veranlassen.\n\nMit freundlichen Grüßen"),
        ],
        attachment: false,
    },
    Seed {
        title: "Übersetzung ins Englische",
        source: Source::Circle,
        days_ago: 400,
        messages: &[
            (Role::User, "Übersetze: „Die Würde des Menschen ist unantastbar.“"),
            (Role::Assistant, "*Human dignity shall be inviolable.*"),
        ],
        attachment: false,
    },
];

/// A tiny valid PNG (2×2, grey), so attachments open in an image viewer.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x00, 0x00, 0x00, 0x00, 0x57, 0xDD, 0x52,
    0xF8, 0x00, 0x00, 0x00, 0x0E, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x68, 0x68, 0x60, 0x68,
    0x68, 0x00, 0x00, 0x06, 0x06, 0x02, 0x01, 0x2C, 0xC1, 0x50, 0xD7, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn main() {
    if std::env::var_os(emberwick_core::paths::ENV_DATA_DIR).is_none() {
        eprintln!("EMBERWICK_DATA_DIR ist nicht gesetzt. Dieses Beispiel schreibt nur in einen Testordner.");
        std::process::exit(2);
    }
    // Only the scratch history folder.
    use emberwick_core::files::{self, Perms};
    files::init(files::Role::Tool);
    let _history = files::grant_dir(
        emberwick_core::paths::history_dir(),
        Perms::READ | Perms::CREATE | Perms::MODIFY | Perms::DELETE,
    )
    .expect("Verlaufsordner");
    let db_path = emberwick_core::paths::history_db();
    let history = History::open_default().expect("Verlauf öffnen");
    files::check_sqlite(&db_path).expect("Datenbank");
    let sql = rusqlite::Connection::open(&db_path).expect("Datenbank öffnen");
    let now = now_ms();
    let extra = std::env::args().nth(1).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);

    let mut count = 0;
    for (i, seed) in SEEDS.iter().enumerate() {
        let id = history
            .create_conversation(seed.source, seed.title, Some("deepseek/deepseek-v4.1-flash"))
            .expect("Unterhaltung anlegen");
        let mut last = None;
        for (role, text) in seed.messages {
            let mut msg = NewMessage::new(*role, text);
            if *role == Role::Assistant {
                msg.model = Some("deepseek/deepseek-v4.1-flash");
            }
            if seed.title == "Abgebrochene Antwort" && *role == Role::Assistant {
                msg.status = MessageStatus::Cancelled;
            }
            last = Some(history.append_message(id, &msg).expect("Nachricht anlegen"));
        }
        if seed.attachment {
            history
                .add_attachment(id, last, AttachmentKind::Crop, "image/png", PNG)
                .expect("Anhang anlegen");
        }
        let when = now - seed.days_ago * DAY - (i as i64) * 7 * 60_000;
        backdate(&sql, id, when);
        count += 1;
    }
    // Many short conversations, to try paging and scrolling.
    for n in 0..extra {
        let title = format!("Kurze Frage Nr. {}", n + 1);
        let id = history
            .create_conversation(Source::Assist, &title, None)
            .expect("Unterhaltung anlegen");
        history
            .append_message(id, &NewMessage::new(Role::User, "Wie spät ist es in Tokio?"))
            .expect("Nachricht anlegen");
        history
            .append_message(id, &NewMessage::new(Role::Assistant, "Tokio ist der deutschen Zeit **8 Stunden** voraus."))
            .expect("Nachricht anlegen");
        backdate(&sql, id, now - (60 + n as i64) * DAY);
        count += 1;
    }
    println!("{count} Unterhaltungen angelegt in {}", db_path.display());
}

fn backdate(sql: &rusqlite::Connection, id: i64, when: i64) {
    sql.execute(
        "UPDATE conversations SET created_at = ?2, updated_at = ?2 WHERE id = ?1",
        rusqlite::params![id, when],
    )
    .expect("Zeitstempel setzen");
    sql.execute(
        "UPDATE messages SET created_at = ?2 + id, updated_at = ?2 + id WHERE conversation_id = ?1",
        rusqlite::params![id, when],
    )
    .expect("Zeitstempel setzen");
}
