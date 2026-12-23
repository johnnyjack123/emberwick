"""Converts the public QA datasets in testdata/raw/ into retrieval test sets.

Outputs (JSON lines, UTF-8) in testdata/:
  corpus_de.jsonl   GermanQuAD paragraphs (train+test) + XQuAD-de paragraphs
  corpus_en.jsonl   SQuAD v1.1 dev paragraphs (XQuAD-en is a subset of them)
  q_gq.jsonl        GermanQuAD test questions          -> corpus_de
  q_xq_de.jsonl     XQuAD German questions             -> corpus_de
  q_xq_en.jsonl     XQuAD English questions            -> corpus_en
  q_xq_en2de.jsonl  XQuAD English questions            -> corpus_de (cross-lingual)
  notes_gq.jsonl    GermanQuAD paragraphs grouped by article (for the chunking test)

Run with the spike venv: .venv/Scripts/python -I scripts/prepare_data.py
"""

import json
import random
import re
import sys
from pathlib import Path

import pyarrow.parquet as pq

ROOT = Path(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent)
RAW = ROOT / "testdata" / "raw"
OUT = ROOT / "testdata"

HEADING = re.compile(r"^=+\s*(.*?)\s*=+\s*$")


def write_jsonl(name, rows):
    with open(OUT / name, "w", encoding="utf-8", newline="\n") as f:
        for r in rows:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    print(f"{name}: {len(rows)}")


def split_germanquad(ctx):
    """GermanQuAD contexts look like 'Title\\n\\n=== Section ===\\nText'."""
    lines = ctx.split("\n")
    title = lines[0].replace("_", " ").strip()
    section = ""
    body = []
    for line in lines[1:]:
        m = HEADING.match(line)
        if m and not section and not body:
            section = m.group(1)
        elif m:
            body.append(m.group(1))
        elif line.strip():
            body.append(line)
    return title, section, "\n".join(body)


def squad_paragraphs(path):
    data = json.load(open(path, encoding="utf-8"))["data"]
    for art in data:
        title = art["title"].replace("_", " ")
        for p in art["paragraphs"]:
            yield title, p


def main():
    rng = random.Random(42)

    # --- German corpus -------------------------------------------------------
    gq = {}
    for split in ("train", "test"):
        gq[split] = pq.read_table(RAW / f"germanquad-{split}.parquet").to_pylist()
    ctx_id = {}
    corpus_de = []
    notes = {}
    for split in ("train", "test"):
        for r in gq[split]:
            c = r["context"]
            if c in ctx_id:
                continue
            did = f"gq{len(ctx_id)}"
            ctx_id[c] = did
            title, section, text = split_germanquad(c)
            body = f"{section}\n{text}" if section else text
            corpus_de.append({"id": did, "title": title, "text": body})
            notes.setdefault(title, []).append({"heading": section, "text": text, "doc": did})

    q_gq = []
    for r in gq["test"]:
        q_gq.append({
            "id": r["id"] if isinstance(r["id"], str) else f"gqq{r['id']}",
            "text": r["question"].strip(),
            "pos": [ctx_id[r["context"]]],
            "answers": sorted(set(a.strip() for a in r["answers"]["text"] if a.strip())),
        })

    xq_de = json.load(open(RAW / "xquad.de.json", encoding="utf-8"))["data"]
    xq_en = json.load(open(RAW / "xquad.en.json", encoding="utf-8"))["data"]
    # XQuAD files are parallel: same article/paragraph/question order and ids.
    xde_doc = {}
    q_xq_de = []
    for ai, art in enumerate(xq_de):
        title_en = xq_en[ai]["title"].replace("_", " ")
        for pi, p in enumerate(art["paragraphs"]):
            did = f"xq{ai}_{pi}"
            corpus_de.append({"id": did, "title": title_en, "text": p["context"]})
            for qa in p["qas"]:
                xde_doc[qa["id"]] = did
                q_xq_de.append({"id": qa["id"], "text": qa["question"].strip(), "pos": [did],
                                "answers": sorted(set(a["text"] for a in qa["answers"]))})

    # --- English corpus ------------------------------------------------------
    corpus_en = []
    en_ctx = {}
    for title, p in squad_paragraphs(RAW / "squad-dev-v1.1.json"):
        if p["context"] in en_ctx:
            continue
        did = f"sq{len(corpus_en)}"
        en_ctx[p["context"]] = did
        corpus_en.append({"id": did, "title": title, "text": p["context"]})

    q_xq_en, q_xq_en2de = [], []
    missing = 0
    for art in xq_en:
        for p in art["paragraphs"]:
            did = en_ctx.get(p["context"])
            if did is None:
                missing += 1
                continue
            for qa in p["qas"]:
                ans = sorted(set(a["text"] for a in qa["answers"]))
                q_xq_en.append({"id": qa["id"], "text": qa["question"].strip(), "pos": [did], "answers": ans})
                q_xq_en2de.append({"id": qa["id"], "text": qa["question"].strip(), "pos": [xde_doc[qa["id"]]],
                                   "answers": []})
    if missing:
        print(f"warning: {missing} XQuAD-en paragraphs not found in SQuAD dev", file=sys.stderr)

    write_jsonl("corpus_de.jsonl", corpus_de)
    write_jsonl("corpus_en.jsonl", corpus_en)
    write_jsonl("q_gq.jsonl", q_gq)
    write_jsonl("q_xq_de.jsonl", q_xq_de)
    write_jsonl("q_xq_en.jsonl", q_xq_en)
    write_jsonl("q_xq_en2de.jsonl", q_xq_en2de)

    # Articles in random but fixed order; sections keep dataset order.
    note_rows = [{"title": t, "sections": s} for t, s in notes.items()]
    rng.shuffle(note_rows)
    write_jsonl("notes_gq.jsonl", note_rows)
    sizes = sorted(len(n["sections"]) for n in note_rows)
    print(f"articles: {len(note_rows)}, sections per article median {sizes[len(sizes)//2]}, max {sizes[-1]}")


if __name__ == "__main__":
    main()
