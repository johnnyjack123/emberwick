"""Markdown tables from out/eval, out/bench and out/embed (numbers for RESULTS.md).

    python -I summarize.py <out dir>
"""
import json
import pathlib
import sys

out = pathlib.Path(sys.argv[1])


def de(x, n=3):
    return f"{x:.{n}f}".replace(".", ",")


print("## Suche und Schlagwörter (out/eval)\n")
print("| Lauf | de R@1 | de R@5 | de R@10 | de MRR | en R@1 | en R@5 | en R@10 | en MRR | Tags de mAP | de P@10 | de P@5 (geprüft) | en mAP | en P@10 |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|")
for f in sorted((out / "eval").glob("*.json")):
    if f.name.startswith("fuse-"):
        continue
    d = json.loads(f.read_text(encoding="utf-8"))
    r = d["retrieval"]
    cells = []
    for lang in ("de", "en"):
        x = r[lang]["f32"]
        cells += [de(x["r1"]), de(x["r5"]), de(x["r10"]), de(x["mrr10"])]
    tags = {}
    for t in d["tagging"]:
        if t["template"] in ("ensemble", "query"):
            tags[t["lang"]] = t["raw"]
    td, te = tags.get("de"), tags.get("en")
    cells += [de(td["map_verified"]), de(td["p10_query"]), f'{de(td["p5"])} ({de(td["p5_verified"])})'] if td else ["–"] * 3
    cells += [de(te["map_verified"]), de(te["p10_query"])] if te else ["–"] * 2
    print(f"| {d['name']} | " + " | ".join(cells) + " |")

print("\n## Fusion (out/eval/fuse-*)\n")
for f in sorted((out / "eval").glob("fuse-*.json")):
    print(f"{f.stem}:")
    for row in json.loads(f.read_text(encoding="utf-8")):
        x = row["ret"]
        print(f"  {row['lang']} w={row['w']:.1f}: R@1 {de(x['r1'])} R@5 {de(x['r5'])} R@10 {de(x['r10'])} MRR {de(x['mrr10'])}")

print("\n## Tempo (out/bench)\n")
print("| Modell | Threads | Eco | Dekodieren | Modell je Bild | CPU-s je Bild | Spitze privat (Index) | Anfrage | RAM Text | Laden Bild/Text | Fremdlast |")
print("|---|---|---|---|---|---|---|---|---|---|---|")
for f in sorted((out / "bench").glob("*.json")):
    d = json.loads(f.read_text(encoding="utf-8"))
    if "infer_ms" not in d:
        continue
    print(
        f"| {d['model']} | {d['threads']} | {'ja' if d['eco'] else '–'} | {de(d['decode_ms'], 1)} ms | {de(d['infer_ms'], 0)} ms | "
        f"{de(d['cpu_s_per_image'], 2)} | {de(d['peak_index_private'], 0)} MiB | {de(d['query_ms'], 0)} ms | "
        f"{de(d['private_text'], 0)} MiB | {de(d['vision_load_s'], 2)} / {de(d['text_load_s'], 2)} s | {d['foreign_load'] * 100:.0f} % |"
    )
for f in sorted((out / "bench").glob("florence-*.json")):
    print(f.stem, f.read_text(encoding="utf-8"))
