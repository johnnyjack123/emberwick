"""Fetch a small German test set for the STT benchmark.

FLEURS de_de is only published as one 570 MB tar.gz per split, and the
datasets-server rows API refuses it (parquet row groups exceed its scan
limit). A gzip stream can be read front to back, so we stream the archive and
stop after enough clips: only a few dozen MB are transferred.

Usage: python -I scripts/fetch_testdata.py [--count 25] [--out testdata]
Needs ffmpeg on PATH. Writes testdata/fleurs/*.wav (16 kHz mono s16) and testdata/fleurs/manifest.jsonl
({"audio": "<file>", "text": "<raw transcription>"}).
"""

import argparse
import csv
import io
import json
import pathlib
import subprocess
import sys
import tarfile
import urllib.request
import wave

BASE = "https://huggingface.co/datasets/google/fleurs/resolve/main/data/de_de"


def open_url(url):
    req = urllib.request.Request(url, headers={"User-Agent": "stt-bench-spike"})
    return urllib.request.urlopen(req, timeout=60)


def load_transcripts():
    """file_name -> (sentence_id, raw_transcription)."""
    with open_url(f"{BASE}/test.tsv") as resp:
        text = resp.read().decode("utf-8")
    out = {}
    # FLEURS TSVs contain unescaped quotes, so the csv quoting logic must be off.
    for row in csv.reader(io.StringIO(text), delimiter="\t", quoting=csv.QUOTE_NONE):
        if len(row) >= 3:
            out[row[1]] = (row[0], row[2])
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--count", type=int, default=25)
    ap.add_argument("--out", default="testdata")
    args = ap.parse_args()

    out_dir = pathlib.Path(args.out) / "fleurs"
    out_dir.mkdir(parents=True, exist_ok=True)
    transcripts = load_transcripts()
    print(f"{len(transcripts)} transcripts in test.tsv", file=sys.stderr)

    seen_sentences = set()
    manifest = []
    with open_url(f"{BASE}/audio/test.tar.gz") as resp:
        # "r|gz" = pure streaming mode, no seeking; lets us stop early.
        with tarfile.open(fileobj=resp, mode="r|gz") as tar:
            for member in tar:
                if not member.isfile() or not member.name.endswith(".wav"):
                    continue
                name = pathlib.PurePosixPath(member.name).name
                meta = transcripts.get(name)
                if meta is None:
                    continue
                sentence_id, text = meta
                # Several speakers read the same sentence; one take per sentence
                # keeps the vocabulary diverse.
                if sentence_id in seen_sentences:
                    continue
                data = tar.extractfile(member).read()
                fname = f"fleurs_{sentence_id}_{name}"
                # FLEURS ships float32 WAV; normalise everything to 16 kHz mono
                # s16 so the Rust side only has to handle one format.
                subprocess.run(
                    ["ffmpeg", "-loglevel", "error", "-y", "-i", "pipe:0",
                     "-ar", "16000", "-ac", "1", "-sample_fmt", "s16", str(out_dir / fname)],
                    input=data, check=True)
                with wave.open(str(out_dir / fname)) as w:
                    seconds = w.getnframes() / w.getframerate()
                seen_sentences.add(sentence_id)
                manifest.append({"audio": fname, "text": text, "seconds": round(seconds, 2)})
                print(f"{len(manifest):3d} {seconds:5.1f}s {text[:70]}", file=sys.stderr)
                if len(manifest) >= args.count:
                    break

    with open(out_dir / "manifest.jsonl", "w", encoding="utf-8") as f:
        for m in manifest:
            f.write(json.dumps(m, ensure_ascii=False) + "\n")
    total = sum(m["seconds"] for m in manifest)
    print(f"wrote {len(manifest)} clips, {total:.0f} s audio", file=sys.stderr)


if __name__ == "__main__":
    main()
