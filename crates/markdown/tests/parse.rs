use pilotlight_markdown::{
    Alignment, Block, CodeBlock, Inline, InlineStyle, List, ListItem, StyleSpan, StyledText, Table,
    inlines_to_plain_text, parse, styled_text, to_plain_text,
};

fn text(s: &str) -> Inline {
    Inline::Text(s.to_owned())
}

fn para(s: &str) -> Block {
    Block::Paragraph(vec![text(s)])
}

fn link(url: &str, children: Vec<Inline>) -> Inline {
    Inline::Link {
        url: url.to_owned(),
        children,
    }
}

fn only_inlines(src: &str) -> Vec<Inline> {
    match parse(src).as_slice() {
        [Block::Paragraph(p)] => p.clone(),
        other => panic!("expected one paragraph for {src:?}, got {other:?}"),
    }
}

// ---------- blocks ----------

#[test]
fn headings() {
    let blocks = parse(
        "# Eins\n## Zwei\n### Drei\n#### Vier\n##### Fünf\n###### Sechs\n\nÜbersicht\n=========\n\nGröße\n-----\n",
    );
    let levels: Vec<u8> = blocks
        .iter()
        .map(|b| match b {
            Block::Heading { level, .. } => *level,
            _ => 0,
        })
        .collect();
    assert_eq!(levels, vec![1, 2, 3, 4, 5, 6, 1, 2]);
    assert_eq!(
        blocks[4],
        Block::Heading {
            level: 5,
            content: vec![text("Fünf")]
        }
    );
    assert_eq!(
        blocks[7],
        Block::Heading {
            level: 2,
            content: vec![text("Größe")]
        }
    );
}

#[test]
fn paragraphs_and_breaks() {
    assert_eq!(
        parse("Erste Zeile\nzweite Zeile  \ndritte\\\nvierte\n\nNeuer Absatz"),
        vec![
            Block::Paragraph(vec![
                text("Erste Zeile"),
                Inline::SoftBreak,
                text("zweite Zeile"),
                Inline::HardBreak,
                text("dritte"),
                Inline::HardBreak,
                text("vierte"),
            ]),
            para("Neuer Absatz"),
        ]
    );
}

#[test]
fn bullet_and_ordered_lists() {
    assert_eq!(
        parse("- a\n- b\n"),
        vec![Block::List(List {
            start: None,
            tight: true,
            items: vec![
                ListItem {
                    task: None,
                    blocks: vec![para("a")]
                },
                ListItem {
                    task: None,
                    blocks: vec![para("b")]
                },
            ]
        })]
    );
    assert_eq!(
        parse("3. drei\n4. vier\n\n5. fünf\n"),
        vec![Block::List(List {
            start: Some(3),
            tight: false,
            items: vec![
                ListItem {
                    task: None,
                    blocks: vec![para("drei")]
                },
                ListItem {
                    task: None,
                    blocks: vec![para("vier")]
                },
                ListItem {
                    task: None,
                    blocks: vec![para("fünf")]
                },
            ]
        })]
    );
}

#[test]
fn tight_item_with_code_and_trailing_text() {
    let blocks = parse("- vorher\n  ```\n  code\n  ```\n  nachher\n- b");
    let Block::List(l) = &blocks[0] else { panic!() };
    assert!(l.tight);
    assert_eq!(
        l.items[0].blocks,
        vec![
            para("vorher"),
            Block::CodeBlock(CodeBlock {
                lang: None,
                text: "code".into(),
                closed: true
            }),
            para("nachher"),
        ]
    );
}

#[test]
fn task_lists() {
    let blocks = parse("- [ ] offen\n- [x] erledigt\n- [X] auch\n- normal\n");
    let Block::List(l) = &blocks[0] else { panic!() };
    let tasks: Vec<_> = l.items.iter().map(|i| i.task).collect();
    assert_eq!(tasks, vec![Some(false), Some(true), Some(true), None]);
    assert_eq!(l.items[1].blocks, vec![para("erledigt")]);
}

#[test]
fn nested_lists() {
    let blocks = parse("- a\n  1. b\n     - c\n");
    let Block::List(l1) = &blocks[0] else {
        panic!()
    };
    let Block::List(l2) = &l1.items[0].blocks[1] else {
        panic!()
    };
    assert_eq!(l2.start, Some(1));
    let Block::List(l3) = &l2.items[0].blocks[1] else {
        panic!()
    };
    assert_eq!(l3.items[0].blocks, vec![para("c")]);
}

#[test]
fn code_blocks() {
    assert_eq!(
        parse("```rust title=\"x\"\nfn main() {}\n```\n"),
        vec![Block::CodeBlock(CodeBlock {
            lang: Some("rust".into()),
            text: "fn main() {}".into(),
            closed: true
        })]
    );
    assert_eq!(
        parse("    eingerückt\n    zweite\n"),
        vec![Block::CodeBlock(CodeBlock {
            lang: None,
            text: "eingerückt\nzweite".into(),
            closed: true
        })]
    );
    assert_eq!(
        parse("~~~\nohne Ende\n"),
        vec![Block::CodeBlock(CodeBlock {
            lang: None,
            text: "ohne Ende".into(),
            closed: false
        })]
    );
    assert_eq!(
        parse("```\n\n```"),
        vec![Block::CodeBlock(CodeBlock {
            lang: None,
            text: String::new(),
            closed: true
        })]
    );
    // Closed implicitly by the end of its container.
    assert!(matches!(
        &parse("> ```\n> x\n\nDanach")[0],
        Block::Quote(q) if matches!(&q[0], Block::CodeBlock(c) if c.closed)
    ));
    assert!(matches!(
        &parse("- ```\n  x\n")[0],
        Block::List(l) if matches!(&l.items[0].blocks[0], Block::CodeBlock(c) if !c.closed)
    ));
}

#[test]
fn quotes() {
    assert_eq!(
        parse("> Zitat **fett**\n>\n> > innen\n"),
        vec![Block::Quote(vec![
            Block::Paragraph(vec![text("Zitat "), Inline::Strong(vec![text("fett")])]),
            Block::Quote(vec![para("innen")]),
        ])]
    );
}

#[test]
fn rules() {
    assert_eq!(
        parse("a\n\n---\n\n***\n\n___"),
        vec![para("a"), Block::Rule, Block::Rule, Block::Rule]
    );
}

#[test]
fn tables() {
    assert_eq!(
        parse("| Links | Mitte | Rechts | Nichts |\n|:--|:-:|--:|---|\n| `a` | **b** | c |\n"),
        vec![Block::Table(Table {
            alignments: vec![
                Alignment::Left,
                Alignment::Center,
                Alignment::Right,
                Alignment::None
            ],
            header: vec![
                vec![text("Links")],
                vec![text("Mitte")],
                vec![text("Rechts")],
                vec![text("Nichts")]
            ],
            rows: vec![vec![
                vec![Inline::Code("a".into())],
                vec![Inline::Strong(vec![text("b")])],
                vec![text("c")],
                vec![],
            ]],
        })]
    );
}

#[test]
fn html() {
    assert_eq!(
        parse("<div>\n  Größe\n</div>\n\nA<br>B<br/>C<BR />D <b>fett</b>"),
        vec![
            Block::Paragraph(vec![
                text("<div>"),
                Inline::HardBreak,
                text("  Größe"),
                Inline::HardBreak,
                text("</div>"),
            ]),
            Block::Paragraph(vec![
                text("A"),
                Inline::HardBreak,
                text("B"),
                Inline::HardBreak,
                text("C"),
                Inline::HardBreak,
                text("D <b>fett</b>"),
            ]),
        ]
    );
}

#[test]
fn link_reference_definitions() {
    assert_eq!(
        parse("[Doku][d] und [d]\n\n[d]: https://example.com \"Titel\"\n"),
        vec![Block::Paragraph(vec![
            link("https://example.com", vec![text("Doku")]),
            text(" und "),
            link("https://example.com", vec![text("d")]),
        ])]
    );
}

// ---------- inlines ----------

#[test]
fn emphasis_kinds() {
    assert_eq!(
        only_inlines("**fett** *kursiv* _auch_ __fett__ ~~weg~~ ~auch~ ***beides***"),
        vec![
            Inline::Strong(vec![text("fett")]),
            text(" "),
            Inline::Emphasis(vec![text("kursiv")]),
            text(" "),
            Inline::Emphasis(vec![text("auch")]),
            text(" "),
            Inline::Strong(vec![text("fett")]),
            text(" "),
            Inline::Strikethrough(vec![text("weg")]),
            text(" "),
            Inline::Strikethrough(vec![text("auch")]),
            text(" "),
            Inline::Emphasis(vec![Inline::Strong(vec![text("beides")])]),
        ]
    );
}

#[test]
fn code_spans() {
    assert_eq!(
        only_inlines("Nutze `cargo **build**` oder `` a`b ``."),
        vec![
            text("Nutze "),
            Inline::Code("cargo **build**".into()),
            text(" oder "),
            Inline::Code("a`b".into()),
            text("."),
        ]
    );
}

#[test]
fn links_images_autolinks() {
    assert_eq!(
        only_inlines(
            "[**Doku**](https://doc.rust-lang.org \"Titel\") ![Bild *alt*](b.png) <https://x.de> <mail@x.de>"
        ),
        vec![
            link(
                "https://doc.rust-lang.org",
                vec![Inline::Strong(vec![text("Doku")])]
            ),
            text(" "),
            link(
                "b.png",
                vec![text("Bild "), Inline::Emphasis(vec![text("alt")])]
            ),
            text(" "),
            link("https://x.de", vec![text("https://x.de")]),
            text(" "),
            link("mailto:mail@x.de", vec![text("mail@x.de")]),
        ]
    );
}

#[test]
fn bare_urls() {
    assert_eq!(
        only_inlines(
            "Siehe https://de.wikipedia.org/wiki/Größe_(Physik)). Oder http://x.de, **https://y.de** und `https://kein.link`."
        ),
        vec![
            text("Siehe "),
            link(
                "https://de.wikipedia.org/wiki/Größe_(Physik)",
                vec![text("https://de.wikipedia.org/wiki/Größe_(Physik)")]
            ),
            text("). Oder "),
            link("http://x.de", vec![text("http://x.de")]),
            text(", "),
            Inline::Strong(vec![link("https://y.de", vec![text("https://y.de")])]),
            text(" und "),
            Inline::Code("https://kein.link".into()),
            text("."),
        ]
    );
    // Not inside existing links.
    assert_eq!(
        only_inlines("[https://a.de ist toll](https://b.de)"),
        vec![link("https://b.de", vec![text("https://a.de ist toll")])]
    );
    assert_eq!(
        only_inlines("http:// und xhttps://a.de"),
        vec![text("http:// und xhttps://a.de")]
    );
}

#[test]
fn adjacent_text_is_merged() {
    assert_eq!(
        only_inlines("Größe & Gewicht &amp; [nicht] *ein Link* \\*x\\*"),
        vec![
            text("Größe & Gewicht & [nicht] "),
            Inline::Emphasis(vec![text("ein Link")]),
            text(" *x*"),
        ]
    );
    assert_eq!(
        only_inlines("Das ist **unvollständig"),
        vec![text("Das ist **unvollständig")]
    );
}

#[test]
fn umlauts_everywhere() {
    let src = "# Übersicht\n\n„Größe“ an der *Straße* – `ä` [Öl](https://ö.de/ß)\n\n| Spalte Ä |\n|---|\n| ü |\n\n```\nß\n```";
    let blocks = parse(src);
    assert_eq!(
        blocks[0],
        Block::Heading {
            level: 1,
            content: vec![text("Übersicht")]
        }
    );
    assert_eq!(
        to_plain_text(&blocks),
        "Übersicht\n\n„Größe“ an der Straße – ä Öl (https://ö.de/ß)\n\nSpalte Ä\nü\n\nß"
    );
}

// ---------- plain text ----------

#[test]
fn plain_text_document() {
    let src = "## Titel\n\nAbsatz mit **fett** und [Link](https://x.de) und <https://y.de>.\nZweite Zeile.\n\n- eins\n- zwei\n  - verschachtelt\n    1. tief\n- [ ] offen\n- [x] erledigt\n\n7. sieben\n8. acht\n\n> Zitat\n>\n> - Liste im Zitat\n\n---\n\n| A | B |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n```rust\nfn main() {}\n```";
    assert_eq!(
        to_plain_text(&parse(src)),
        "Titel\n\n\
         Absatz mit fett und Link (https://x.de) und https://y.de. Zweite Zeile.\n\n\
         • eins\n• zwei\n  • verschachtelt\n    1. tief\n☐ offen\n☑ erledigt\n\n\
         7. sieben\n8. acht\n\n\
         > Zitat\n>\n> • Liste im Zitat\n\n\
         ———\n\n\
         A\tB\n1\t2\n3\t4\n\n\
         fn main() {}"
    );
}

#[test]
fn plain_text_list_items_with_several_blocks() {
    let src = "1. Erster\n\n   Fortsetzung\n\n   ```\n   code\n   zeile\n   ```\n2. Zweiter";
    assert_eq!(
        to_plain_text(&parse(src)),
        "1. Erster\n   Fortsetzung\n   code\n   zeile\n2. Zweiter".replace("   ", "  ")
    );
}

#[test]
fn plain_text_inlines() {
    assert_eq!(
        inlines_to_plain_text(&[
            text("a"),
            Inline::SoftBreak,
            Inline::Code("b".into()),
            Inline::HardBreak,
            link("https://x.de", vec![text("https://x.de")]),
            text(" "),
            link("mailto:m@x.de", vec![text("m@x.de")]),
            text(" "),
            link("https://y.de", vec![]),
        ]),
        "a b\nhttps://x.de m@x.de https://y.de"
    );
}

// ---------- styled text ----------

fn style(strong: bool, emphasis: bool, strike: bool, code: bool) -> InlineStyle {
    InlineStyle {
        strong,
        emphasis,
        strike,
        code,
    }
}

#[test]
fn styled_text_spans() {
    let inl = only_inlines(
        "Die **Größe *ist*** `x` und ~~weg~~ [Link **fett**](https://x.de) [zwei](https://y.de)\nEnde",
    );
    let st = styled_text(&inl);
    assert_eq!(st.text, "Die Größe ist x und weg Link fett zwei Ende");
    assert_eq!(
        st.links,
        vec!["https://x.de".to_owned(), "https://y.de".to_owned()]
    );
    let n = InlineStyle::default();
    let expect: Vec<(&str, InlineStyle, Option<usize>)> = vec![
        ("Die ", n, None),
        ("Größe ", style(true, false, false, false), None),
        ("ist", style(true, true, false, false), None),
        (" ", n, None),
        ("x", style(false, false, false, true), None),
        (" und ", n, None),
        ("weg", style(false, false, true, false), None),
        (" ", n, None),
        ("Link ", n, Some(0)),
        ("fett", style(true, false, false, false), Some(0)),
        (" ", n, None),
        ("zwei", n, Some(1)),
        (" Ende", n, None),
    ];
    let got: Vec<(&str, InlineStyle, Option<usize>)> = st
        .spans
        .iter()
        .map(|s| (&st.text[s.range.clone()], s.style, s.link))
        .collect();
    assert_eq!(got, expect);
    check_span_invariants(&st);
}

#[test]
fn styled_text_breaks_and_merging() {
    let st = styled_text(&[
        text("a"),
        Inline::SoftBreak,
        text("b"),
        Inline::HardBreak,
        Inline::Strong(vec![text("c")]),
        Inline::Strong(vec![text("d")]),
    ]);
    assert_eq!(st.text, "a b\ncd");
    assert_eq!(
        st.spans,
        vec![
            StyleSpan {
                range: 0..4,
                style: InlineStyle::default(),
                link: None
            },
            StyleSpan {
                range: 4..6,
                style: style(true, false, false, false),
                link: None
            },
        ]
    );
    assert_eq!(styled_text(&[]), StyledText::default());
}

fn check_span_invariants(st: &StyledText) {
    let mut pos = 0;
    for w in st.spans.windows(2) {
        assert!(
            w[0].style != w[1].style || w[0].link != w[1].link,
            "unmerged spans"
        );
    }
    for s in &st.spans {
        assert_eq!(s.range.start, pos, "gap or overlap");
        assert!(s.range.end > s.range.start);
        assert!(st.text.is_char_boundary(s.range.start) && st.text.is_char_boundary(s.range.end));
        pos = s.range.end;
    }
    assert_eq!(pos, st.text.len(), "spans must cover the text");
}

#[test]
fn styled_text_invariants_on_answers() {
    fn visit(blocks: &[Block]) {
        for b in blocks {
            match b {
                Block::Heading { content, .. } | Block::Paragraph(content) => {
                    check_span_invariants(&styled_text(content))
                }
                Block::List(l) => l.items.iter().for_each(|i| visit(&i.blocks)),
                Block::Quote(q) => visit(q),
                Block::Table(t) => t
                    .header
                    .iter()
                    .chain(t.rows.iter().flatten())
                    .for_each(|c| check_span_invariants(&styled_text(c))),
                Block::CodeBlock(_) | Block::Rule => {}
            }
        }
    }
    visit(&parse(
        "# **Größe** *und* `Übersicht`\n\n- [a **b**](https://x.de) ~~c~~\n\n| **x** | y |\n|---|---|\n| `z` | [ü](u) |\n\n> *zitat* https://q.de.",
    ));
}
