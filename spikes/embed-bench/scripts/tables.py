"""Prints the Markdown tables for RESULTS.md from the JSON files in out/.

Run: python -X utf8 scripts/tables.py <spike dir>
"""

import json
import sys
from pathlib import Path

OUT = Path(sys.argv[1]) / "out"


def load(p):
    return json.loads(p.read_text(encoding="utf-8"))


def de(x, digits=2):
    return f"{x:.{digits}f}".replace(".", ",")


def quality():
    print("\n### Qualität\n")
    print("| Modell | GermanQuAD R@5 / R@10 / MRR@10 | XQuAD-de R@5 / MRR@10 | XQuAD-en R@5 / MRR@10 | XQuAD en→de R@5 / MRR@10 | gekürzte Absätze (de) |")
    print("|---|---|---|---|---|---|")
    for p in sorted((OUT / "eval").glob("*.json")):
        r = load(p)
        s = {name: m for name, _, m in r["sets"]}
        g, xd, xe, x2 = s["GermanQuAD"], s["XQuAD-de"], s["XQuAD-en"], s["XQuAD en->de"]
        trunc = next((c["truncated"] for c in r.get("corpora", []) if c["corpus"] == "corpus_de"), "–")
        print(f"| {r['model']} | {de(g['r5'],3)} / {de(g['r10'],3)} / **{de(g['mrr10'],3)}** | {de(xd['r5'],3)} / {de(xd['mrr10'],3)} | "
              f"{de(xe['r5'],3)} / {de(xe['mrr10'],3)} | {de(x2['r5'],3)} / {de(x2['mrr10'],3)} | {trunc} |")


def speed():
    print("\n### Tempo und Speicher\n")
    rows = {}
    for p in sorted((OUT / "bench").glob("*.json")):
        r = load(p)
        rows.setdefault(r["model"], {})[(r["threads"], r["eco"], r["arena"])] = r
    print("| Modell | Platte | nach Laden privat / WS | Laden Tokenizer + Sitzung | Anfrage (Median) t2 / t8 | Chunks/s ~250 Tok. t2 / t8 | Chunks/s ~400 Tok. t2 / t8 | CPU-s je Chunk (~250) t2 / t8 | Spitze privat: ~250 Batch 1 / ~400 Batch 8 | Fremdlast t2 / t8 |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for model, d in rows.items():
        t2, t8 = d.get((2, False, True)), d.get((8, False, True))
        if not t2 or not t8:
            continue

        def cps(r, length, batch):
            return next((x for x in r["runs"] if x["length"] == length and x["batch"] == batch), None)

        b1 = lambda r, l: cps(r, l, 1)
        foreign = lambda r: max(x.get("foreign_load", 0) for x in r["runs"])
        # Runs go ~250 b1, ~250 b8, ~400 b1, ~400 b8 and the arena keeps what it
        # grew, so only the first run shows the batch-1 peak cleanly.
        peak1 = cps(t2, "~250", 1)["peak_private"]
        peak8 = max(x["peak_private"] for r in (t2, t8) for x in r["runs"])
        print(f"| {model} | {de(t2['disk_mib'],0)} MiB | {de(t2['mem_after_load']['private'],0)} / {de(t2['mem_after_load']['ws'],0)} MiB | "
              f"{de(t2['load_secs_tokenizer'])} + {de(t2['load_secs_session'])} s | {de(t2['query_ms_median'],1)} / {de(t8['query_ms_median'],1)} ms | "
              f"{de(b1(t2,'~250')['chunks_per_sec'],1)} / {de(b1(t8,'~250')['chunks_per_sec'],1)} | {de(b1(t2,'~400')['chunks_per_sec'],1)} / {de(b1(t8,'~400')['chunks_per_sec'],1)} | "
              f"{de(b1(t2,'~250')['cpu_secs_per_chunk'],3)} / {de(b1(t8,'~250')['cpu_secs_per_chunk'],3)} | {de(peak1,0)} / {de(peak8,0)} MiB | "
              f"{de(foreign(t2)*100,0)} / {de(foreign(t8)*100,0)} % |")
    print("\nBatch 8 gegenüber Batch 1 (Chunks/s, ~250 Tokens, 8 Threads):\n")
    for model, d in rows.items():
        t8 = d.get((8, False, True))
        if t8:
            b = {x["batch"]: x["chunks_per_sec"] for x in t8["runs"] if x["length"] == "~250"}
            print(f"- {model}: " + ", ".join(f"Batch {k}: {de(v,1)}" for k, v in sorted(b.items())))
    extra = [(m, k, r) for m, d in rows.items() for k, r in d.items() if k[1] or not k[2]]
    if extra:
        print("\nVarianten (EcoQoS, ohne Arena):\n")
        for m, k, r in extra:
            run = next(x for x in r["runs"] if x["length"] == "~250" and x["batch"] == 1)
            print(f"- {m} t{k[0]} eco={k[1]} arena={k[2]}: {de(run['chunks_per_sec'],1)} Chunks/s, {de(run['cpu_secs_per_chunk'],3)} CPU-s/Chunk, "
                  f"nach Laden {de(r['mem_after_load']['private'],0)} MiB, Spitze {de(run['peak_private'],0)} MiB")


def vecfmt():
    for p in sorted((OUT / "vecfmt").glob("*.json")):
        print(f"\n#### Vektorformate {p.stem}\n")
        print("| Format | Bytes/Vektor | GermanQuAD R@10 / MRR@10 | XQuAD-de | XQuAD-en | XQuAD en→de |")
        print("|---|---|---|---|---|---|")
        for r in load(p):
            cells = [f"{de(m['r10'],3)} / {de(m['mrr10'],3)}" for _, _, m in r["sets"]]
            print(f"| {r['format']} | {r['bytes_per_vector']} | " + " | ".join(cells) + " |")


def chunks():
    print("\n### Chunking\n")
    print("| Modell | max. Tokens | Überlappung | Kopfzeile | Chunks | Ø Tokens | Notiz R@1 / MRR@10 | Antwort-Chunk @1 / @5 / @10 | Einbetten |")
    print("|---|---|---|---|---|---|---|---|---|")
    for p in sorted((OUT / "chunkeval").glob("*.json")):
        for r in load(p):
            pr = r["params"]
            n = r["note_level"]
            print(f"| {p.stem} | {pr['max_tokens']} | {pr['overlap_sentences']} | {'ja' if pr['header'] else 'nein'} | {r['chunks']} | {de(r['avg_tokens'],0)} | "
                  f"{de(n['r1'],3)} / {de(n['mrr10'],3)} | {de(r['answer_hit1'],3)} / {de(r['answer_hit5'],3)} / {de(r['answer_hit10'],3)} | {de(r['embed_secs'],0)} s |")


def tok():
    print("\n### Tokenizer\n")
    print("| Implementierung | Modell | identisch | Laden | RAM privat | kalt / warm (Mio. Tokens/s) |")
    print("|---|---|---|---|---|---|")
    for p in sorted(OUT.glob("tok-*.json")):
        for r in load(p):
            if r.get("error"):
                print(f"| {r['implementation']} | {r['model']} | Fehler: {r['error'][:80]} | | | |")
                continue
            label = "tokenizers-0.22 (fancy-regex)" if p.stem.startswith("tok-fancy022") else r["implementation"]
            print(f"| {label} | {r['model']} | {r['identical']}/{r['texts']} | {de(r['load_ms'],0)} ms | {de(r['private_mib'],0)} MiB | "
                  f"{de(r['tokens_per_sec_cold']/1e6,1)} / {de(r['tokens_per_sec']/1e6,1)} |")


def index():
    for p in sorted((OUT / "index").glob("*.json")):
        r = load(p)
        b, s, q = r["build"], r["sync_after_edits"], r["search"]
        print(f"\n#### Index {p.stem}\n")
        print(f"- Tresor: {r['vault_files']} Notizen, {de(r['vault_mib'],1)} MiB; {b['chunks_total']} Chunks, {b['tokens_embedded']} Tokens")
        print(f"- Aufbau: {de(b['secs_total'],0)} s (einlesen {de(b['secs_scan'],1)} s, zerlegen {de(b['secs_chunk'],1)} s, einbetten {de(b['secs_embed'],0)} s, "
              f"SQLite {de(b['secs_db'],1)} s), CPU {de(b['cpu_secs'],0)} s, Spitze {de(b['peak_private'],0)} MiB privat / {de(b['peak_ws'],0)} MiB WS; "
              f"nach Laden {de(r['mem_after_load']['private'],0)} MiB; Fremdlast {de(r.get('build_foreign_load', 0)*100,0)} %")
        print(f"- Datenbank: f32+FTS {de(r['db_mib_f32_fts'],1)} MiB, f32 {de(r['db_mib_f32'],1)} MiB, int8+FTS {de(r['db_mib_i8_fts'],1)} MiB, int8 {de(r['db_mib_i8'],1)} MiB")
        print(f"- Abgleich ohne Änderung: {de(r['sync_noop']['secs_total']*1000,0)} ms")
        print(f"- Abgleich nach Änderungen {r['mutations']}: {de(s['secs_total'],1)} s, {s['chunks_embedded']} Chunks neu eingebettet, {s['chunks_reused']} wiederverwendet "
              f"(gleicher Inhalt nur berührt: {s['touched_same_hash']}, geändert {s['changed']}, neu {s['added']}, entfernt {s['removed']})")
        print(f"- Suche: {q['vectors']} Vektoren laden {de(q['load_vectors_ms'],0)} ms ({de(q['vectors_mib'],1)} MiB), Anfrage einbetten {de(q['query_embed_ms'],1)} ms, "
              f"Durchsuchen {de(q['scan_ms'],2)} ms, Top 10 lesen {de(q['fetch_top10_ms'],2)} ms, FTS5 {de(q['fts_ms'],2)} ms")


def search():
    p = OUT / "search.json"
    if not p.exists():
        return
    r = load(p)
    print("\n### Brute-Force-Suche\n")
    print("| Vektoren | Dim. | Format | Threads | ms je Anfrage | RAM |")
    print("|---|---|---|---|---|---|")
    for x in r["memory"]:
        print(f"| {x['n']} | {x['dim']} | {x['format']} | {x['threads']} | {de(x['ms'],2)} | {de(x['vectors_mib'],1)} MiB |")
    print("\n| Vektoren | Dim. | Format | SQLite-Datei | alle lesen | Suche direkt aus SQLite |")
    print("|---|---|---|---|---|---|")
    for x in r["sqlite"]:
        print(f"| {x['n']} | {x['dim']} | {x['format']} | {de(x['db_mib'],1)} MiB | {de(x['load_all_ms'],0)} ms | {de(x['scan_from_db_ms'],0)} ms |")


if __name__ == "__main__":
    for f in (tok, quality, speed, vecfmt, chunks, index, search):
        f()
