mod common;

use common::*;
use pilotlight_markdown::{Block, BlockId, CodeBlock, Inline, StreamingDocument, Table, parse};

fn text(s: &str) -> Inline {
    Inline::Text(s.to_owned())
}

fn streamed(chunks: &[&str]) -> StreamingDocument {
    let mut doc = StreamingDocument::new();
    for c in chunks {
        doc.push(c);
    }
    doc
}

fn last_block(doc: &StreamingDocument) -> &Block {
    &doc.blocks().last().expect("a block").block
}

fn contains_literal(inlines: &[Inline], needle: &str) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Text(t) | Inline::Code(t) => t.contains(needle),
        Inline::Strong(c) | Inline::Emphasis(c) | Inline::Strikethrough(c) => {
            contains_literal(c, needle)
        }
        Inline::Link { children, .. } => contains_literal(children, needle),
        _ => false,
    })
}

// ---------- property-style: every chunking of realistic answers ----------

#[test]
fn every_chunking_of_every_answer_converges_and_keeps_frozen_blocks() {
    for (a, answer) in ANSWERS.iter().enumerate() {
        for (name, chunks) in all_chunkings(answer) {
            stream_checked(answer, &chunks, &format!("answer {a}, {name}"));
        }
    }
}

#[test]
fn many_random_chunkings() {
    let mut rng = XorShift(7);
    for answer in ANSWERS {
        for _ in 0..20 {
            let seed = rng.next() | 1;
            let chunks = random_chunks(answer, seed);
            stream_checked(answer, &chunks, &format!("seed {seed:#x}"));
        }
    }
}

#[test]
fn concatenated_answers_stream_correctly() {
    let full = ANSWERS.join("\n\n");
    stream_checked(&full, &chunks_of(&full, 5), "concat size 5");
    stream_checked(&full, &random_chunks(&full, 99), "concat random");
}

// ---------- awkward split points ----------

fn split_everywhere(full: &str) {
    for (i, _) in full.char_indices().skip(1) {
        let chunks = [&full[..i], &full[i..]];
        stream_checked(full, &chunks, &format!("split at {i} of {full:?}"));
    }
    stream_checked(full, &chunks_of(full, 1), &format!("chars of {full:?}"));
}

#[test]
fn split_between_strong_stars() {
    let full = "Das ist *";
    let mut doc = StreamingDocument::new();
    doc.push(full);
    doc.push("*fett** und mehr.");
    doc.finish();
    assert_eq!(
        doc.blocks()[0].block,
        Block::Paragraph(vec![
            text("Das ist "),
            Inline::Strong(vec![text("fett")]),
            text(" und mehr.")
        ])
    );
    split_everywhere("Das ist **fett** und *kursiv*, ~~weg~~ und __auch fett__.");
}

#[test]
fn split_inside_fence_marker() {
    let mut doc = StreamingDocument::new();
    doc.push("Text\n\n``");
    assert_eq!(doc.blocks().len(), 1, "half a fence must not show");
    doc.push("`rust\n");
    assert_eq!(
        last_block(&doc),
        &Block::CodeBlock(CodeBlock {
            lang: Some("rust".into()),
            text: String::new(),
            closed: false
        })
    );
    doc.push("let größe = 1;\n``");
    assert_eq!(
        last_block(&doc),
        &Block::CodeBlock(CodeBlock {
            lang: Some("rust".into()),
            text: "let größe = 1;".into(),
            closed: false
        }),
        "a half closing fence must not leak into the code"
    );
    doc.push("`\nDanach.");
    assert!(matches!(&doc.blocks()[1].block, Block::CodeBlock(c) if c.closed));
    split_everywhere("Text\n\n```rust\nlet größe = 1;\n```\nDanach.");
}

#[test]
fn split_between_link_bracket_and_paren() {
    let mut doc = StreamingDocument::new();
    doc.push("Siehe [Übersicht]");
    assert_eq!(
        last_block(&doc),
        &Block::Paragraph(vec![text("Siehe Übersicht")]),
        "no brackets before the url arrives"
    );
    doc.push("(https://example.com/ü");
    assert_eq!(
        last_block(&doc),
        &Block::Paragraph(vec![
            text("Siehe "),
            Inline::Link {
                url: "https://example.com/ü".into(),
                children: vec![text("Übersicht")]
            }
        ])
    );
    split_everywhere(
        "Siehe [Übersicht](https://example.com/übersicht) und **[fett](https://x.de)**.",
    );
}

#[test]
fn split_inside_table_delimiter_row() {
    let full = "| Größe | Wert |\n|:--|--:|\n| a | 1 |\n| b | **2** |\n";
    let mut doc = StreamingDocument::new();
    doc.push("| Größe | Wert |\n|:-");
    assert!(matches!(last_block(&doc), Block::Table(t) if t.rows.is_empty()));
    doc.push("-|--:|\n| a");
    assert!(matches!(last_block(&doc), Block::Table(t) if t.rows.len() == 1));
    split_everywhere(full);
}

#[test]
fn split_inside_br() {
    let mut doc = StreamingDocument::new();
    doc.push("Zeile eins<b");
    assert_eq!(
        last_block(&doc),
        &Block::Paragraph(vec![text("Zeile eins")])
    );
    doc.push("r>Zeile zwei");
    assert_eq!(
        last_block(&doc),
        &Block::Paragraph(vec![
            text("Zeile eins"),
            Inline::HardBreak,
            text("Zeile zwei")
        ])
    );
    split_everywhere("Zeile eins<br>Zeile zwei<br />Zeile drei");
}

#[test]
fn split_inside_url() {
    let mut doc = StreamingDocument::new();
    doc.push("Mehr unter https://exa");
    assert!(matches!(
        last_block(&doc),
        Block::Paragraph(v) if matches!(v.last(), Some(Inline::Link { url, .. }) if url == "https://exa")
    ));
    doc.push("mple.com/größe.");
    doc.finish();
    assert_eq!(
        last_block(&doc),
        &Block::Paragraph(vec![
            text("Mehr unter "),
            Inline::Link {
                url: "https://example.com/größe".into(),
                children: vec![text("https://example.com/größe")]
            },
            text(".")
        ])
    );
    split_everywhere("Mehr unter https://example.com/a_b_c. Und <https://x.de>.");
}

// ---------- what partial input looks like ----------

#[test]
fn partial_strong_shows_strong() {
    let doc = streamed(&["Erster Absatz.\n\n", "Das ist **fe", "tt"]);
    let Block::Paragraph(p) = last_block(&doc) else {
        panic!("paragraph expected")
    };
    assert_eq!(
        p,
        &vec![text("Das ist "), Inline::Strong(vec![text("fett")])]
    );
    assert!(!contains_literal(p, "*"));
}

#[test]
fn partial_link_shows_link() {
    let doc = streamed(&["Ein [Link](https://exa"]);
    assert_eq!(
        last_block(&doc),
        &Block::Paragraph(vec![
            text("Ein "),
            Inline::Link {
                url: "https://exa".into(),
                children: vec![text("Link")]
            }
        ])
    );
    let doc = streamed(&["Ein [Li"]);
    assert_eq!(last_block(&doc), &Block::Paragraph(vec![text("Ein Li")]));
}

#[test]
fn partial_code_fence_shows_open_code_block() {
    let doc = streamed(&["```rust\nfn main() {"]);
    assert_eq!(
        last_block(&doc),
        &Block::CodeBlock(CodeBlock {
            lang: Some("rust".into()),
            text: "fn main() {".into(),
            closed: false
        })
    );
}

#[test]
fn partial_table_header_shows_table() {
    let doc = streamed(&["Tabelle:\n\n", "| A | B |"]);
    assert_eq!(
        last_block(&doc),
        &Block::Table(Table {
            alignments: vec![pilotlight_markdown::Alignment::None; 2],
            header: vec![vec![text("A")], vec![text("B")]],
            rows: vec![]
        })
    );
    let doc = streamed(&["| Größe | **Üb"]);
    assert!(matches!(
        last_block(&doc),
        Block::Table(t) if t.header == vec![vec![text("Größe")], vec![Inline::Strong(vec![text("Üb")])]]
    ));
}

#[test]
fn partial_markup_lines_show_nothing() {
    let mut doc = StreamingDocument::new();
    let u = doc.push("## ");
    assert!(doc.blocks().is_empty());
    assert!(u.is_empty());
    for prefix in ["Text\n", "Text\n\n", "- Punkt\n", "> Zitat\n"] {
        for marker in [
            "#", "##", "## ", "-", "- ", "*", "* ", "+ ", "1.", "1. ", "12)", ">", "> ", "`", "``",
            "```", "```rust", "~~~", "|", "|---|:-", "---", "===", "***", "- [", "- [ ]",
        ] {
            let mut doc = StreamingDocument::new();
            doc.push(prefix);
            let before = doc.blocks().to_vec();
            let mut u = pilotlight_markdown::Update::default();
            for c in chunks_of(marker, 1) {
                u = doc.push(c);
            }
            assert_eq!(doc.blocks(), &before[..], "{prefix:?} + {marker:?}");
            assert!(u.is_empty());
        }
    }
    doc.push("Titel\n\nText\n");
    let n = doc.blocks().len();
    for partial in ["\n1", ".", " ", "[", " ", "]", " "] {
        doc.push(partial);
        assert_eq!(doc.blocks().len(), n, "after {:?}", doc.source());
    }
    doc.push("Aufgabe");
    assert!(matches!(
        last_block(&doc),
        Block::List(l) if l.items[0].task == Some(false)
    ));
}

#[test]
fn no_stray_markers_while_streaming_char_by_char() {
    // Every intermediate state of these inputs must be free of literal markup.
    for full in [
        "Das ist **fett** und *kursiv* und ~~weg~~.",
        "Nutze `cargo build --release` und [die Doku](https://doc.rust-lang.org/).",
        "**Größe:** 3 *Meter*",
    ] {
        let mut doc = StreamingDocument::new();
        for c in chunks_of(full, 1) {
            doc.push(c);
            if let Some(Block::Paragraph(p)) = doc.blocks().last().map(|b| &b.block) {
                for bad in ["*", "~", "`", "[", "]", "(http"] {
                    assert!(
                        !contains_literal_outside_code(p, bad),
                        "literal {bad:?} visible for {:?}: {p:?}",
                        doc.source()
                    );
                }
            }
        }
    }
}

fn contains_literal_outside_code(inlines: &[Inline], needle: &str) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Text(t) => t.contains(needle),
        Inline::Strong(c) | Inline::Emphasis(c) | Inline::Strikethrough(c) => {
            contains_literal_outside_code(c, needle)
        }
        Inline::Link { children, .. } => contains_literal_outside_code(children, needle),
        _ => false,
    })
}

#[test]
fn heading_does_not_flicker_into_rule_or_setext() {
    let mut doc = StreamingDocument::new();
    doc.push("Absatz\n");
    let before = doc.blocks().to_vec();
    for c in ["-", "-", "-"] {
        doc.push(c);
        assert_eq!(doc.blocks(), &before[..], "no setext/rule flicker");
    }
    doc.push("\n");
    assert!(matches!(last_block(&doc), Block::Heading { level: 2, .. }));
    assert_eq!(doc.blocks()[0].id, before[0].id);
    assert_eq!(doc.blocks()[0].revision, before[0].revision + 1);
}

// ---------- structure ----------

#[test]
fn nested_lists_three_levels() {
    let full = "1. Erste Ebene\n   - zweite Ebene\n     1. dritte Ebene\n     2. noch eine\n   - zweite, Größe\n2. Erste Ebene, Punkt 2\n\n   Lockerer Absatz.\n\n- neue Liste\n  - [x] erledigt\n  - [ ] offen\n";
    let blocks = parse(full);
    assert_eq!(blocks.len(), 2);
    let Block::List(outer) = &blocks[0] else {
        panic!()
    };
    assert_eq!(outer.start, Some(1));
    assert!(!outer.tight);
    let Block::List(second) = &outer.items[0].blocks[1] else {
        panic!()
    };
    assert!(second.tight);
    assert_eq!(second.start, None);
    let Block::List(third) = &second.items[0].blocks[1] else {
        panic!()
    };
    assert_eq!(third.start, Some(1));
    assert_eq!(third.items.len(), 2);
    assert_eq!(
        third.items[1].blocks,
        vec![Block::Paragraph(vec![text("noch eine")])]
    );
    let Block::List(tasks) = &blocks[1] else {
        panic!()
    };
    let Block::List(inner) = &tasks.items[0].blocks[1] else {
        panic!()
    };
    assert_eq!(inner.items[0].task, Some(true));
    assert_eq!(inner.items[1].task, Some(false));
    for (name, chunks) in all_chunkings(full) {
        stream_checked(full, &chunks, &name);
    }
}

#[test]
fn code_fence_closed_several_chunks_later() {
    let chunks = [
        "Vorher.\n\n```python\n",
        "def größe(x):\n",
        "    return x ** 2\n",
        "# [x](y) **nicht fett**\n",
        "``",
        "`\n",
        "\nNachher mit **fett**.",
    ];
    let mut doc = StreamingDocument::new();
    let mut code_id: Option<BlockId> = None;
    for (i, c) in chunks.iter().enumerate() {
        doc.push(c);
        if (1..=4).contains(&i) {
            let b = &doc.blocks()[1];
            code_id.get_or_insert(b.id);
            assert_eq!(Some(b.id), code_id, "code block keeps its id while growing");
            assert!(matches!(&b.block, Block::CodeBlock(c) if !c.closed));
        }
    }
    let full: String = chunks.concat();
    let b = &doc.blocks()[1];
    assert_eq!(Some(b.id), code_id);
    assert_eq!(
        b.block,
        Block::CodeBlock(CodeBlock {
            lang: Some("python".into()),
            text: "def größe(x):\n    return x ** 2\n# [x](y) **nicht fett**".into(),
            closed: true
        })
    );
    doc.finish();
    assert_eq!(plain_blocks(&doc), parse(&full));
    stream_checked(&full, &chunks, "fence chunks");
}

#[test]
fn tilde_fences_stream() {
    let full = "~~~\nroh **bleibt** [x](y)\n~~~\n\n~~~~js\nlet a = `b`;\n~~~~\n";
    let blocks = parse(full);
    assert_eq!(
        blocks,
        vec![
            Block::CodeBlock(CodeBlock {
                lang: None,
                text: "roh **bleibt** [x](y)".into(),
                closed: true
            }),
            Block::CodeBlock(CodeBlock {
                lang: Some("js".into()),
                text: "let a = `b`;".into(),
                closed: true
            }),
        ]
    );
    for (name, chunks) in all_chunkings(full) {
        stream_checked(full, &chunks, &name);
    }
}

#[test]
fn code_block_content_is_never_repaired() {
    let mut doc = StreamingDocument::new();
    for c in chunks_of("```\nlet x = **y; // [a](b\n", 1) {
        doc.push(c);
        if let Some(Block::CodeBlock(cb)) = doc.blocks().last().map(|b| &b.block) {
            assert!(
                "let x = **y; // [a](b".starts_with(&cb.text),
                "code text was altered: {:?}",
                cb.text
            );
        }
    }
}

// ---------- ids, revisions, updates ----------

#[test]
fn ids_and_revisions() {
    let mut doc = StreamingDocument::new();
    let u = doc.push("Hallo");
    assert_eq!(u.first_changed, Some(0));
    let id0 = doc.blocks()[0].id;
    assert_eq!(doc.blocks()[0].revision, 0);
    let u = doc.push(" Welt");
    assert_eq!(u.first_changed, Some(0));
    assert_eq!(doc.blocks()[0].id, id0);
    assert_eq!(doc.blocks()[0].revision, 1);
    let u = doc.push("\n");
    assert_eq!(u.first_changed, None, "a newline changes nothing visible");
    assert_eq!(doc.blocks()[0].revision, 1);
    let u = doc.push("\n## Größe");
    assert_eq!(u.first_changed, Some(1));
    assert_eq!(doc.blocks().len(), 2);
    assert!(doc.blocks()[1].id > id0);
    let frozen = doc.blocks()[0].clone();
    doc.push(" und mehr\n\nAbsatz");
    assert_eq!(doc.blocks()[0], frozen);
    let u = doc.finish();
    assert!(u.is_empty());
    assert!(doc.is_finished());
    assert!(doc.push("ignoriert").is_empty());
    assert!(!doc.source().contains("ignoriert"));
}

#[test]
fn link_reference_definition_removes_block_and_finish_resolves() {
    let mut doc = StreamingDocument::new();
    doc.push("Siehe [Doku][d].\n\n");
    doc.push("[d]:");
    let lit = doc.blocks().last().unwrap().id;
    assert_eq!(doc.blocks().len(), 2);
    let u = doc.push(" https://example.com/doku\n");
    assert_eq!(u.removed, vec![lit]);
    assert_eq!(doc.blocks().len(), 1);
    doc.push("\nNoch ein Absatz.");
    assert_eq!(doc.blocks().len(), 2);
    let first = doc.blocks()[0].clone();
    let u = doc.finish();
    // Only the full parse knows the definition: the frozen paragraph changes.
    assert_eq!(u.first_changed, Some(0));
    assert_eq!(doc.blocks()[0].id, first.id);
    assert_eq!(doc.blocks()[0].revision, first.revision + 1);
    assert!(matches!(
        &doc.blocks()[0].block,
        Block::Paragraph(p) if matches!(&p[1], Inline::Link { url, .. } if url == "https://example.com/doku")
    ));
}

#[test]
fn finish_reports_changes_by_position() {
    let mut doc = StreamingDocument::new();
    doc.push("Text mit **offen");
    let id = doc.blocks()[0].id;
    let rev = doc.blocks()[0].revision;
    let u = doc.finish();
    // Without the streaming repair the "**" is literal again.
    assert_eq!(u.first_changed, Some(0));
    assert_eq!(doc.blocks()[0].id, id);
    assert_eq!(doc.blocks()[0].revision, rev + 1);
    assert_eq!(
        doc.blocks()[0].block,
        Block::Paragraph(vec![text("Text mit **offen")])
    );
}

#[test]
fn plain_text_of_streaming_document() {
    let mut doc = StreamingDocument::new();
    for c in chunks_of("# Übersicht\n\n- Größe\n- Straße\n\n```\nx\n```", 3) {
        doc.push(c);
    }
    doc.finish();
    assert_eq!(doc.to_plain_text(), "Übersicht\n\n• Größe\n• Straße\n\nx");
}

#[test]
fn german_text_survives_streaming() {
    let full = "„Größe“ und „Übersicht“ an der **Straße** – *ÄÖÜ äöü ß*.";
    for (name, chunks) in all_chunkings(full) {
        let doc = stream_checked(full, &chunks, &name);
        assert_eq!(
            doc.to_plain_text(),
            "„Größe“ und „Übersicht“ an der Straße – ÄÖÜ äöü ß."
        );
    }
}
