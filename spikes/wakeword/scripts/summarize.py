"""Tables for RESULTS.md from the eval JSON files in out/.

Usage: python -I scripts/summarize.py out/pos_*.json   (positives: recall by group)
       python -I scripts/summarize.py --neg out/neg_*.json
"""
import collections
import json
import sys


def group(ev):
    l = ev["labels"]
    if l["src"] == "win":
        return "Windows " + ("de" if l["lang"] == "de" else "en" if l["lang"] == "en" else "andere Sprachen")
    if l["src"] == "piper":
        return "Piper de (nie im Training)"
    return "Piper de (Training Hey Pilo)"


def pos(path, th=0.5):
    r = json.load(open(path, encoding="utf-8"))
    evs = r["positives"]["per_event"]
    rows = collections.defaultdict(lambda: [0, 0])
    lat = []
    for e in evs:
        hit = e["max"] >= th
        keys = [group(e), "alle"]
        if e["labels"]["src"] == "win" and e["labels"]["lang"] in ("de", "en"):
            keys.append("de+en Windows, " + e["labels"]["cond"])
        for key in keys:
            rows[key][0] += hit
            rows[key][1] += 1
        if e["labels"]["src"] == "win" and e["labels"]["lang"] in ("de", "en"):
            k = "de+en Windows, " + ("mit Befehl" if e["labels"].get("follow") == "cmd" else "allein")
            rows[k][0] += hit
            rows[k][1] += 1
        if hit and e.get("lat_ms_at_0.5") is not None:
            lat.append(e["lat_ms_at_0.5"])
    lat.sort()
    print(f"== {path} (threshold {th})")
    for k in sorted(rows):
        a, n = rows[k]
        print(f"  {k:40s} {a / n:6.1%}  ({a}/{n})")
    if lat:
        print(f"  latency after phrase end: p50 {lat[len(lat) // 2]:.0f} ms, p90 {lat[int(len(lat) * 0.9)]:.0f} ms")


def neg(path):
    r = json.load(open(path, encoding="utf-8"))
    print(f"== {path}")
    for n in r["negatives"]:
        parts = [f"{t['threshold']:.2f}: {t['false_accepts']} ({t['per_hour']:.2f}/h)" for t in n["per_threshold"]]
        print(f"  {n['name']:12s} {n['hours']:.2f} h  rtf {n['rtf']:.4f}  " + "  ".join(parts))


if __name__ == "__main__":
    args = sys.argv[1:]
    if args and args[0] == "--neg":
        for p in args[1:]:
            neg(p)
    else:
        th = 0.5
        if args and args[0].startswith("--th="):
            th = float(args.pop(0)[5:])
        for p in args:
            pos(p, th)
