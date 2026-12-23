mod common;

use std::time::{Duration, Instant};

use common::chunks_of;
use pilotlight_markdown::{StreamingDocument, parse};

/// Realistic top-level blocks of an LLM answer; `{n}` makes each copy unique.
const BLOCKS: &[&str] = &[
    "## Abschnitt {n}: Übersicht über die Größe\n",
    "Hier folgt eine **ausführliche Erklärung** zu Punkt {n}. Die *Größe* der Datenstruktur hängt von mehreren Faktoren ab, \
     etwa der Ausrichtung im Speicher, der Anzahl der Felder und dem Ziel-Prozessor. Mehr dazu unter https://doc.rust-lang.org/std/mem/ \
     und in der [Dokumentation](https://doc.rust-lang.org/book/). Außerdem gilt: `size_of::<T>()` liefert den Wert zur Compile-Zeit.\n",
    "- Erster Punkt zu {n} mit `code`\n- Zweiter Punkt mit **fett**\n  - verschachtelt, Straße\n  - noch einer\n- Dritter Punkt\n",
    "```rust\nfn beispiel_{n}() -> usize {\n    let größe = std::mem::size_of::<u64>();\n    größe * 2 // **kein** [Link](x)\n}\n```\n",
    "| Typ | Größe {n} |\n|:--|--:|\n| `u8` | 1 |\n| `u64` | 8 |\n| `String` | 24 |\n",
    "> **Hinweis {n}:** Zitate können auch *mehrere* Zeilen haben,\n> und sie enden erst mit einer Leerzeile.\n",
];

fn answer(min_len: usize) -> String {
    let mut s = String::new();
    let mut n = 0;
    while s.len() < min_len {
        let block = BLOCKS[n % BLOCKS.len()].replace("{n}", &n.to_string());
        s.push_str(&block);
        s.push('\n');
        n += 1;
    }
    s
}

fn max_block_len() -> usize {
    BLOCKS.iter().map(|b| b.len() + 8).max().unwrap()
}

struct Run {
    pushes: usize,
    parsed: u64,
    total: Duration,
    max: Duration,
}

fn stream(full: &str) -> Run {
    let mut doc = StreamingDocument::new();
    let chunks = chunks_of(full, 4);
    let mut max = Duration::ZERO;
    let start = Instant::now();
    for c in &chunks {
        let t = Instant::now();
        doc.push(c);
        max = max.max(t.elapsed());
    }
    let total = start.elapsed();
    doc.finish();
    assert_eq!(
        doc.blocks()
            .iter()
            .map(|b| b.block.clone())
            .collect::<Vec<_>>(),
        parse(full)
    );
    Run {
        pushes: chunks.len(),
        parsed: doc.parsed_bytes(),
        total,
        max,
    }
}

#[test]
fn push_cost_is_proportional_to_the_tail() {
    let small = answer(10_000);
    let large = answer(20_000);
    let a = stream(&small);
    let b = stream(&large);
    // Each push may parse the tail twice (unfixed + fixed); the tail never
    // exceeds the largest block plus the chunk.
    let bound = |r: &Run, n: usize| 2 * r.pushes as u64 * (max_block_len() as u64 + 4) + n as u64;
    assert!(
        a.parsed <= bound(&a, small.len()),
        "10 KB: parsed {} bytes",
        a.parsed
    );
    assert!(
        b.parsed <= bound(&b, large.len()),
        "20 KB: parsed {} bytes",
        b.parsed
    );
    let ratio = b.parsed as f64 / a.parsed as f64;
    let size_ratio = large.len() as f64 / small.len() as f64;
    assert!(
        ratio < size_ratio * 1.3,
        "parsed bytes grew {ratio:.2}x for {size_ratio:.2}x the input: not linear"
    );
}

/// Timing benchmark; run with
/// `cargo test --release -p pilotlight-markdown --test perf -- --ignored --nocapture`.
#[test]
#[ignore]
fn push_timing() {
    let small = answer(10_000);
    let large = answer(20_000);
    // Worst cases: the whole answer is one top-level block, so the tail is
    // the entire document.
    let code: String = std::iter::once("```rust\n".to_owned())
        .chain((0..250).map(|i| format!("    let größe_{i} = berechne({i}) * 2;\n")))
        .collect();
    let list: String = (0..200)
        .map(|i| format!("- Punkt {i} mit **fett** und `code`, Straße\n"))
        .collect();
    // Warm up allocator and caches.
    stream(&small);
    let a = stream(&small);
    let b = stream(&large);
    let c = stream(&code);
    let d = stream(&list);
    for (name, len, r) in [
        ("10 KB mixed", small.len(), &a),
        ("20 KB mixed", large.len(), &b),
        ("one code block", code.len(), &c),
        ("one long list", list.len(), &d),
    ] {
        println!(
            "{name}: {len} bytes, {} pushes, total {:?}, avg {:.1} µs/push, max {:.1} µs, parsed {:.1} KB ({:.0} B/push)",
            r.pushes,
            r.total,
            r.total.as_secs_f64() * 1e6 / r.pushes as f64,
            r.max.as_secs_f64() * 1e6,
            r.parsed as f64 / 1024.0,
            r.parsed as f64 / r.pushes as f64,
        );
    }
    let per_push_a = a.total.as_secs_f64() / a.pushes as f64;
    let per_push_b = b.total.as_secs_f64() / b.pushes as f64;
    assert!(
        per_push_b < per_push_a * 2.0,
        "per-push time grew with document length: {per_push_a:e}s -> {per_push_b:e}s"
    );
}
