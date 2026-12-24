"""Prints one Markdown table row per run from out/<label>/run.json and asr.json.

    python -X utf8 -I summary.py <main checkout>/spikes/tts-bench/out [label-prefix ...]
"""

import json
import sys
from pathlib import Path


def pct(t, k):
    v = t.get(k)
    return f"{v['wer'] * 100:.1f}" if v else "–"


def sample_groups(items, lang):
    """Splits the sample set: normalised samples in the voice's language, the
    unnormalised variants (_roh) and the English paragraph read by a German voice."""
    g = {"norm": [0, 0], "roh": [0, 0], "fremd": [0, 0]}
    for it in items:
        if it["set"] != "samples":
            continue
        k = "roh" if it["id"].endswith("_roh") else ("norm" if it["id"].startswith(lang + "_") else "fremd")
        g[k][0] += it["word_edits"]
        g[k][1] += it["ref_words"]
    return {k: (f"{e / n * 100:.1f}" if n else "–") for k, (e, n) in g.items()}


def main():
    out = Path(sys.argv[1])
    prefixes = sys.argv[2:]
    print("| Lauf | Laden ms | privat geladen MB | Spitze privat MB | Spitze WS MB | erstes Audio kalt/warm ms | bis Komma ms | RTF | WER wer % | WER text roh/norm % | WER Proben norm/roh/en % | UTMOS Sätze/Proben |")
    print("|---|---|---|---|---|---|---|---|---|---|---|---|")
    for d in sorted(out.iterdir()):
        if not (d / "run.json").exists() or (prefixes and not any(d.name.startswith(p) for p in prefixes)):
            continue
        r = json.load(open(d / "run.json", encoding="utf-8"))
        asr = json.load(open(d / "asr.json", encoding="utf-8")) if (d / "asr.json").exists() else {"totals": {}, "items": []}
        a = asr["totals"]
        sg = sample_groups(asr["items"], r["lang"])
        mos = json.load(open(d / "mos.json", encoding="utf-8"))["totals"] if (d / "mos.json").exists() else {}
        utmos = "/".join(f"{mos[k]:.2f}" if k in mos else "–" for k in ("wer", "samples"))
        m0, m1, m2 = r["mem_start"], r["mem_loaded"], r["mem_end"]
        fa = r.get("first_audio") or {}
        w = [i for i in r["items"] if i["set"] == "wer"]
        rtf = sum(i["synth_ms"] for i in w) / 1e3 / max(1e-9, sum(i["audio_s"] for i in w)) if w else float("nan")
        first = f"{fa['cold_ms']:.0f}/{fa['warm_median_ms']:.0f}" if fa else "–"
        part = f"{fa['part_warm_median_ms']:.0f}" if fa else "–"
        print(
            f"| {r['label']} | {r['load_ms']:.0f} | {m1['private_mb'] - m0['private_mb']:.0f} | {m2['peak_private_mb'] - m0['private_mb']:.0f} | "
            f"{m2['peak_working_set_mb']:.0f} | {first} | {part} | {rtf:.3f} | {pct(a, 'wer')} | {pct(a, 'text_raw')}/{pct(a, 'text_norm')} | {sg['norm']}/{sg['roh']}/{sg['fremd']} | {utmos} |"
        )


if __name__ == "__main__":
    main()
