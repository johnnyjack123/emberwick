"""Fetch a German multi-speaker subset of Multilingual LibriSpeech (MLS).

MLS German is read audiobook speech with speaker ids (CC BY 4.0). The
Hugging Face datasets-server serves every row as a small opus file, so only
the selected utterances are transferred instead of the 1+ GB parquet.

Used for: false accepts per hour on German speech (test split), speaker
verification (test split, speaker ids) and negatives for the custom
wake-word training (dev split, disjoint speakers).

Usage: python -I scripts/fetch_mls.py --split test --per-speaker 40 --out testdata/mls
Needs ffmpeg on PATH. Writes <out>/<split>/<speaker>/<id>.wav (16 kHz mono s16)
and <out>/<split>/manifest.jsonl.
"""

import argparse
import collections
import json
import pathlib
import subprocess
import sys
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor

ROWS = "https://datasets-server.huggingface.co/rows?dataset=facebook/multilingual_librispeech&config=german"


def get_json(url):
    for attempt in range(5):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "wakeword-spike"})
            with urllib.request.urlopen(req, timeout=60) as r:
                return json.load(r)
        except Exception as e:  # rate limits and transient 5xx
            print(f"retry {attempt}: {e}", file=sys.stderr)
            time.sleep(3 * (attempt + 1))
    raise RuntimeError(url)


def list_rows(split):
    rows = []
    offset = 0
    while True:
        d = get_json(f"{ROWS}&split={split}&offset={offset}&length=100")
        batch = d.get("rows", [])
        for r in batch:
            row = r["row"]
            rows.append({
                "id": row["id"],
                "speaker": row["speaker_id"],
                "duration": row["audio_duration"],
                "text": row["transcript"],
                "src": row["audio"][0]["src"],
            })
        offset += len(batch)
        total = d.get("num_rows_total", 0)
        print(f"{split}: {offset}/{total}", file=sys.stderr)
        if not batch or offset >= total:
            break
    return rows


def fetch(row, out_dir):
    dst = out_dir / row["speaker"] / f"{row['id']}.wav"
    if dst.exists():
        return dst
    dst.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(row["src"], headers={"User-Agent": "wakeword-spike"})
    with urllib.request.urlopen(req, timeout=120) as r:
        data = r.read()
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-i", "pipe:0", "-ar", "16000", "-ac", "1",
                    "-sample_fmt", "s16", str(dst)], input=data, check=True)
    return dst


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--split", default="test")
    ap.add_argument("--per-speaker", type=int, default=40)
    ap.add_argument("--out", default="testdata/mls")
    args = ap.parse_args()

    out_dir = pathlib.Path(args.out) / args.split
    out_dir.mkdir(parents=True, exist_ok=True)
    rows = list_rows(args.split)
    by_spk = collections.defaultdict(list)
    for r in rows:
        by_spk[r["speaker"]].append(r)
    # Take utterances spread over each speaker's chapters instead of the first N,
    # so the speaker-verification trials are not all from one recording session.
    picked = []
    for spk, rs in sorted(by_spk.items()):
        step = max(1, len(rs) // args.per_speaker)
        picked.extend(rs[::step][: args.per_speaker])
    hours = sum(r["duration"] for r in picked) / 3600
    print(f"{len(by_spk)} speakers, {len(picked)} utterances, {hours:.2f} h", file=sys.stderr)

    with ThreadPoolExecutor(8) as ex:
        for i, _ in enumerate(ex.map(lambda r: fetch(r, out_dir), picked)):
            if i % 100 == 0:
                print(f"downloaded {i}/{len(picked)}", file=sys.stderr)

    with open(out_dir / "manifest.jsonl", "w", encoding="utf-8") as f:
        for r in picked:
            f.write(json.dumps({"audio": f"{r['speaker']}/{r['id']}.wav", "speaker": r["speaker"],
                                "duration": r["duration"], "text": r["text"]}, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
