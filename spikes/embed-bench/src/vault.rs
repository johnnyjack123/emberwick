//! A synthetic Obsidian-style vault from public text (GermanQuAD, XQuAD,
//! SQuAD paragraphs): frontmatter, headings, wiki links, lists, tasks, code,
//! tables and daily notes, mostly German. Never touches real notes.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;

use crate::data::{self, Article, Doc};

/// splitmix64: deterministic without a rand dependency.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const TAGS: &[&str] = &["wissen", "geschichte", "technik", "natur", "politik", "kultur", "lesen", "idee", "projekt/ki", "projekt/haus", "uni", "arbeit", "reise", "gesundheit"];
const FOLDERS: &[&str] = &["Wissen", "Wissen/Geschichte", "Wissen/Technik", "Projekte", "Uni", "Lesen", "Inbox"];

fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let b = text.as_bytes();
    for i in 0..b.len() {
        if matches!(b[i], b'.' | b'!' | b'?') && (i + 1 == b.len() || b[i + 1] == b' ' || b[i + 1] == b'\n') {
            let s = text[start..=i].trim();
            if !s.is_empty() {
                out.push(s);
            }
            start = i + 1;
        }
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

fn safe_file_name(title: &str) -> String {
    title.chars().map(|c| if r#"\/:*?"<>|#^[]"#.contains(c) { '-' } else { c }).collect::<String>().trim().to_string()
}

/// Section count per note: mostly short notes, a few long ones.
fn note_size(rng: &mut Rng) -> usize {
    let x = rng.f();
    match x {
        _ if x < 0.45 => 1,
        _ if x < 0.70 => 2,
        _ if x < 0.82 => 3,
        _ if x < 0.90 => 4,
        _ if x < 0.97 => 5 + rng.below(4),
        _ => 9 + rng.below(12),
    }
}

struct Note {
    folder: String,
    title: String,
    body: String,
}

fn frontmatter(rng: &mut Rng, out: &mut String, aliases: Option<&str>) {
    out.push_str("---\n");
    let n = 1 + rng.below(3);
    let tags: Vec<&str> = (0..n).map(|_| *rng.pick(TAGS)).collect();
    if rng.f() < 0.5 {
        let _ = writeln!(out, "tags: [{}]", tags.join(", "));
    } else {
        out.push_str("tags:\n");
        for t in tags {
            let _ = writeln!(out, "  - {t}");
        }
    }
    let _ = writeln!(out, "created: 2025-{:02}-{:02}", 1 + rng.below(12), 1 + rng.below(28));
    if let Some(a) = aliases {
        let _ = writeln!(out, "aliases: [\"{a}\"]");
    }
    out.push_str("---\n");
}

fn paragraph(rng: &mut Rng, text: &str, titles: &[String], out: &mut String) {
    let x = rng.f();
    if x < 0.15 {
        for s in sentences(text) {
            let _ = writeln!(out, "- {s}");
        }
    } else if x < 0.20 {
        for (i, s) in sentences(text).iter().enumerate() {
            let mark = if i % 3 == 0 { "x" } else { " " };
            let _ = writeln!(out, "- [{mark}] {s}");
        }
    } else {
        // Link a random note inside the text, like a real vault.
        let mut ss: Vec<String> = sentences(text).into_iter().map(str::to_string).collect();
        if rng.f() < 0.3 && !ss.is_empty() && !titles.is_empty() {
            let i = rng.below(ss.len());
            let link = format!(" (siehe [[{}]])", rng.pick(titles));
            ss[i].push_str(&link);
        }
        out.push_str(&ss.join(" "));
        out.push('\n');
    }
    out.push('\n');
}

pub fn generate(td: &Path, target: usize, seed: u64) -> Result<Vec<(String, String)>> {
    let mut rng = Rng::new(seed);
    let articles: Vec<Article> = data::jsonl(&td.join("notes_gq.jsonl"))?;
    let de: Vec<Doc> = data::jsonl(&td.join("corpus_de.jsonl"))?;
    let en: Vec<Doc> = data::jsonl(&td.join("corpus_en.jsonl"))?;
    let titles: Vec<String> = articles.iter().map(|a| a.title.clone()).collect();
    let mut notes: Vec<Note> = Vec::new();

    for a in &articles {
        let mut i = 0;
        let mut part = 0;
        while i < a.sections.len() {
            let n = note_size(&mut rng).min(a.sections.len() - i);
            let secs = &a.sections[i..i + n];
            let title = if i == 0 && n == a.sections.len() {
                a.title.clone()
            } else {
                part += 1;
                let h = secs[0].heading.trim();
                if h.is_empty() { format!("{} ({part})", a.title) } else { format!("{} – {h}", a.title) }
            };
            let mut body = String::new();
            let alias = (rng.f() < 0.1).then_some(a.title.as_str());
            frontmatter(&mut rng, &mut body, alias);
            let _ = writeln!(body, "# {title}\n");
            for s in secs {
                if !s.heading.is_empty() && (n > 1 || rng.f() < 0.5) {
                    let _ = writeln!(body, "## {}\n", s.heading);
                }
                for p in s.text.split('\n').filter(|p| !p.trim().is_empty()) {
                    paragraph(&mut rng, p, &titles, &mut body);
                }
            }
            if rng.f() < 0.04 {
                body.push_str("```python\n# Notiz: kleines Hilfsskript\nimport csv\n\nwith open(\"daten.csv\", encoding=\"utf-8\") as f:\n    for zeile in csv.reader(f):\n        print(zeile[0], zeile[-1])\n```\n\n");
            }
            if rng.f() < 0.04 {
                body.push_str("| Jahr | Ereignis | Quelle |\n|---|---|---|\n| 1871 | Reichsgründung | Lexikon |\n| 1990 | Wiedervereinigung | Zeitung |\n\n");
            }
            if rng.f() < 0.5 {
                let _ = writeln!(body, "Siehe auch: [[{}]], [[{}]]", rng.pick(&titles), rng.pick(&titles));
            }
            notes.push(Note { folder: rng.pick(FOLDERS).to_string(), title, body });
            i += n;
        }
    }

    // Translated XQuAD paragraphs: short German notes.
    let xq: Vec<&Doc> = de.iter().filter(|d| d.id.starts_with("xq")).collect();
    for group in xq.chunks(2) {
        let title = format!("{} – Notizen {}", group[0].title, group[0].id);
        let mut body = String::new();
        frontmatter(&mut rng, &mut body, None);
        let _ = writeln!(body, "# {title}\n");
        for d in group {
            paragraph(&mut rng, &d.text, &titles, &mut body);
        }
        notes.push(Note { folder: "Wissen/Übersetzt".into(), title, body });
    }

    // English notes: several SQuAD paragraphs of one article.
    let mut english: Vec<Note> = Vec::new();
    let mut i = 0;
    while i < en.len() {
        let n = (2 + rng.below(6)).min(en.len() - i);
        let docs = &en[i..i + n];
        let title = format!("{} (notes {})", docs[0].title, i);
        let mut body = String::new();
        frontmatter(&mut rng, &mut body, None);
        let _ = writeln!(body, "# {title}\n\n## Summary\n");
        for d in docs {
            paragraph(&mut rng, &d.text, &titles, &mut body);
        }
        english.push(Note { folder: "English".into(), title, body });
        i += n;
    }

    // Mix: ~6 % daily notes, ~14 % English, the rest German.
    let daily_n = target * 6 / 100;
    let english_n = (target * 14 / 100).min(english.len());
    notes.truncate(target - daily_n - english_n);
    notes.extend(english.into_iter().take(english_n));
    let mut day = 0;
    while notes.len() < target {
        day += 1;
        let title = format!("2025-{:02}-{:02}", 1 + (day / 28) % 12, 1 + day % 28);
        let mut body = format!("# {title}\n\n## Aufgaben\n- [ ] Einkaufen: Milch, Brot, Äpfel\n- [x] Mails beantworten\n- [ ] [[{}]] weiterlesen\n\n## Notizen\n", rng.pick(&titles));
        let d = rng.pick(&de);
        if let Some(s) = sentences(&d.text).first() {
            let _ = writeln!(body, "{s}");
        }
        notes.push(Note { folder: "Tagebuch".into(), title, body });
    }
    notes.truncate(target);
    Ok(notes.into_iter().map(|n| (format!("{}/{}.md", n.folder, safe_file_name(&n.title)), n.body)).collect())
}

pub fn write(dir: &Path, files: &[(String, String)]) -> Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    for (rel, body) in files {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, body)?;
    }
    Ok(())
}

pub fn run(args: &crate::Args) -> Result<()> {
    let target: usize = args.num("notes", 2000)?;
    let files = generate(&args.testdata(), target, args.num("seed", 1)?)?;
    let dir = args.testdata().join(args.str_or("name", "vault"));
    write(&dir, &files)?;
    let bytes: usize = files.iter().map(|f| f.1.len()).sum();
    let mut sizes: Vec<usize> = files.iter().map(|f| f.1.len()).collect();
    sizes.sort_unstable();
    eprintln!(
        "{} notes, {:.1} MB, median {} B, p90 {} B, max {} B -> {}",
        files.len(),
        bytes as f64 / 1e6,
        sizes[sizes.len() / 2],
        sizes[sizes.len() * 9 / 10],
        sizes[sizes.len() - 1],
        dir.display()
    );
    Ok(())
}
