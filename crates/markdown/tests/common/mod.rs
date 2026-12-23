#![allow(dead_code)]

use pilotlight_markdown::{Block, DocBlock, StreamingDocument, Update};

pub const ANSWER_TYPES: &str = r#"# Übersicht: Größe von Datentypen in Rust

Hier ist eine **kurze Übersicht** über die *wichtigsten* Typen. Mehr dazu findest du in der [offiziellen Dokumentation](https://doc.rust-lang.org/book/ch03-02-data-types.html) oder unter https://doc.rust-lang.org/std/.

## Ganzzahlen

| Typ | Größe | Vorzeichen |
|:----|:-----:|-----------:|
| `u8` | 1 Byte | nein |
| `i32` | 4 Byte | **ja** |
| `usize` | plattformabhängig | nein |

> **Hinweis:** Die Größe von `usize` hängt von der Zielarchitektur ab.
> Auf 64-Bit-Systemen sind es 8 Byte.

## Beispiel

```rust
fn main() {
    let größe = std::mem::size_of::<u64>();
    println!("Größe: {größe}"); // **kein** Markdown [x](y)
}
```

1. Installiere Rust mit `rustup`.
2. Lege ein neues Projekt an:
   - `cargo new demo`
   - `cd demo`
3. Starte das Programm mit `cargo run`.

~~Veraltet~~: Früher nutzte man `try!` statt `?`.
"#;

pub const ANSWER_SHOPPING: &str = r#"## Einkaufsliste für die Straße

- [x] Äpfel kaufen
- [ ] Brötchen holen
- [ ] **Größere** Tüte mitnehmen

### Ablauf

1. Vorbereitung
   1. Liste prüfen
      - Übersicht drucken
      - Stift *einpacken*
   2. Geld zählen
2. Einkauf

   Im Laden zuerst die *Kühlwaren* holen.

3. Heimweg über die Hauptstraße

Zeile eins<br>Zeile zwei<br />Zeile drei

![Karte der Straße](https://example.com/karte.png)

~~~python
def größe(x):
    return x ** 2  # [x](y) bleibt literal
~~~

> Zitat mit Liste:
> - Punkt eins
> - Punkt _zwei_
>
> Und ein ~~durchgestrichener~~ Satz.

---

Fertig! Bei Fragen: <https://example.com/hilfe>.
"#;

pub const ANSWER_MIXED: &str = r#"Zusammenfassung
===============

Die Funktion `berechne_größe()` liefert die **Größe in Byte**.
Danach folgt eine Erklärung mit ***starker Betonung*** und \*escaped\* Sternchen.

3. Dritter Schritt
4. Vierter Schritt mit [Link](https://de.wikipedia.org/wiki/Straße_(Begriffsklärung))

````markdown
```rust
let x = **nicht fett**;
```
````

Untertitel
----------

Ein Absatz mit einer URL am Satzende https://example.org/pfad?q=ä&x=1. Und noch Text mit `code`, **fett**, *kursiv* und ~~weg~~.

- Ebene 1
  - Ebene 2
    1. Ebene 3a
    2. Ebene 3b
  - zurück auf Ebene 2

- lockere Liste, Punkt A

- lockere Liste, Punkt B

> Verschachtelt:
>
> > Innen **fett** und `Code`.
"#;

pub const ANSWER_PLAIN: &str = "Kurze Antwort: Ja, das geht. Die Übersicht über die Größe der Straße findest du unten.\n\nZweiter Absatz ohne Besonderheiten, aber mit Umlauten: äöü ÄÖÜ ß.";

/// Ends without trailing newline, inside an unclosed fence.
pub const ANSWER_UNCLOSED: &str =
    "Hier der Code:\n\n```rust\nfn main() {\n    println!(\"Größe\");\n}";

/// Block boundaries that only later lines decide.
pub const ANSWER_EDGE: &str = r#"Absatz direkt vor Liste:
- Punkt A mit **fett
  über zwei Zeilen**
- Punkt B
faule Fortsetzung
Absatz nach Liste?

Mehrzeiliger
Absatz mit Setext
---

Text direkt vor Tabelle
| Spalte | Größe |
|---|---|
| a | b |
| `x|y` | **c |

> Zitat
faul fortgesetzt
> und weiter

<div>
HTML-Block mit **Sternen**
</div>

    eingerückter Code
    mit zwei Zeilen

Absatz mit *Betonung
über zwei Zeilen* und Backslash\
Umbruch, [offen und `code

1) Klammer-Liste
2) zweiter Punkt

10. Start bei zehn
11. elf

* Stern-Liste
+ Plus-Liste
- Minus-Liste
2. nicht eins

***

Ende mit Bild ![Größe](https://x.de/g.png "Titel") und <span>HTML</span>."#;

pub const ANSWERS: &[&str] = &[
    ANSWER_TYPES,
    ANSWER_SHOPPING,
    ANSWER_MIXED,
    ANSWER_PLAIN,
    ANSWER_UNCLOSED,
    ANSWER_EDGE,
];

/// Tiny deterministic PRNG so tests need no `rand`.
pub struct XorShift(pub u64);

impl XorShift {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

/// Splits `s` into chunks of `n` chars.
pub fn chunks_of(s: &str, n: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let idx: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
    let mut k = 0;
    while k + 1 < idx.len() {
        let e = (k + n).min(idx.len() - 1);
        out.push(&s[idx[k]..idx[e]]);
        k = e;
    }
    out
}

/// Splits `s` at pseudo-random char boundaries (chunk sizes 1..=12 chars).
pub fn random_chunks(s: &str, seed: u64) -> Vec<&str> {
    let mut rng = XorShift(seed);
    let idx: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
    let mut out = Vec::new();
    let mut k = 0;
    while k + 1 < idx.len() {
        let n = 1 + (rng.next() % 12) as usize;
        let e = (k + n).min(idx.len() - 1);
        out.push(&s[idx[k]..idx[e]]);
        k = e;
    }
    out
}

pub fn all_chunkings(s: &str) -> Vec<(String, Vec<&str>)> {
    let mut v = vec![("chars".to_owned(), chunks_of(s, 1))];
    for n in [2, 3, 7, 16] {
        v.push((format!("size {n}"), chunks_of(s, n)));
    }
    for seed in [0x9E37_79B9_7F4A_7C15, 42, 0xDEAD_BEEF] {
        v.push((format!("random {seed:#x}"), random_chunks(s, seed)));
    }
    v.push(("whole".to_owned(), vec![s]));
    v
}

pub fn plain_blocks(doc: &StreamingDocument) -> Vec<Block> {
    doc.blocks().iter().map(|b| b.block.clone()).collect()
}

/// Streams `chunks` and checks the streaming invariants after every push:
/// every block but the last is frozen (id, revision and content never change
/// again) and equals the block at the same index of the final parse. Returns
/// the finished document.
pub fn stream_checked(full: &str, chunks: &[&str], label: &str) -> StreamingDocument {
    let expected = pilotlight_markdown::parse(full);
    let mut doc = StreamingDocument::new();
    let mut prev: Vec<DocBlock> = Vec::new();
    for (n, chunk) in chunks.iter().enumerate() {
        let update = doc.push(chunk);
        let blocks = doc.blocks();
        check_update(&prev, blocks, &update, label, n);
        let frozen_before = prev.len().saturating_sub(1);
        let frozen_now = blocks.len().saturating_sub(1);
        assert!(
            blocks.len() >= frozen_before,
            "{label}: push {n} removed a frozen block\nsource: {:?}",
            doc.source()
        );
        for i in 0..frozen_before {
            assert_eq!(
                prev[i],
                blocks[i],
                "{label}: frozen block {i} changed at push {n}\nsource: {:?}",
                doc.source()
            );
        }
        for (i, b) in blocks.iter().enumerate().take(frozen_now) {
            assert_eq!(
                Some(&b.block),
                expected.get(i),
                "{label}: block {i} at push {n} differs from final parse\nsource: {:?}",
                doc.source()
            );
        }
        prev = blocks.to_vec();
    }
    let update = doc.finish();
    check_update(&prev, doc.blocks(), &update, label, usize::MAX);
    assert_eq!(
        plain_blocks(&doc),
        expected,
        "{label}: finished blocks != parse(full)"
    );
    let frozen = prev.len().saturating_sub(1);
    for (i, (p, b)) in prev.iter().zip(doc.blocks()).enumerate().take(frozen) {
        assert_eq!(p, b, "{label}: finish changed frozen block {i}");
    }
    assert_eq!(doc.source(), full);
    doc
}

/// `Update` must describe exactly what changed between `before` and `after`.
pub fn check_update(before: &[DocBlock], after: &[DocBlock], u: &Update, label: &str, n: usize) {
    let first_diff = (0..after.len()).find(|&i| before.get(i) != Some(&after[i]));
    assert_eq!(
        u.first_changed, first_diff,
        "{label}: first_changed at push {n}"
    );
    let removed: Vec<_> = before
        .iter()
        .map(|b| b.id)
        .filter(|id| !after.iter().any(|a| a.id == *id))
        .collect();
    assert_eq!(u.removed, removed, "{label}: removed at push {n}");
    for a in after {
        if let Some(b) = before.iter().find(|b| b.id == a.id) {
            if b.block == a.block {
                assert_eq!(
                    a.revision, b.revision,
                    "{label}: revision bumped without change"
                );
            } else {
                assert_eq!(
                    a.revision,
                    b.revision + 1,
                    "{label}: revision not bumped on change"
                );
            }
        }
    }
    let mut ids: Vec<_> = after.iter().map(|b| b.id).collect();
    ids.dedup();
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "{label}: ids not increasing"
    );
}
