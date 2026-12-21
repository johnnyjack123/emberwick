#!/usr/bin/env bash
# Runs the benchmark matrix used for RESULTS.md. Every configuration runs in
# fresh child processes (median of --runs), so peak memory is per config.
# Library defaults = recommended configuration; variants override them.
# Usage (from spikes/ocr-paddle, after cargo build --release):
#   tools/bench-matrix.sh [runs]
set -euo pipefail
cd "$(dirname "$0")/.."
E=./target/release/ocr-paddle.exe
R=${1:-3}
A=testdata/screen/screen100_light.png
B=testdata/crop/screen100_sel900x300.png
C=testdata/screen/screen150_dark.png
D=testdata/scan/scan300_rot1_q75.jpg
OUT=out/matrix.md
DUMP=out/matrix.jsonl
: > "$OUT"; : > "$DUMP"
# PaddleOCR-like setup: whole image at once, per-session arenas, one rec
# session, 4 threads, crops padded to 320 px, box threshold 0.6.
BASE="strip=0+arena=1+workers=1+threads=4+min-width=320+batch-budget=5120+max-batch=16+box-thresh=0.6"
# Other processes distort timings; log the machine's CPU load per section.
load() { powershell.exe -NoProfile -Command "(Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter \"Name='_Total'\").PercentProcessorTime" | tr -d '\r'; }
section() { echo -e "\n### $1\n\nCPU-Last vorher: $(load) %\n" | tee -a "$OUT"; }
m() { "$E" matrix "$@" --runs "$R" --dump "$DUMP" | tee -a "$OUT"; }

section "Basis vs. Empfehlung (Standardwerte der Bibliothek)"
for img in "$B" "$C" "$A" "$D"; do
  echo -e "\n$img\n" | tee -a "$OUT"
  m "$img" --alt "$BASE" --alt "max-side=2560"
done
section "Arena (Empfehlung sonst unverändert) - screen100_light"
m "$A" --vary arena=1,shared,0
section "Det-Streifen (geteilte Arena) - screen100_light"
m "$A" --vary strip=0,512,384,256
section "Rec-Worker x Threads - screen100_light"
m "$A" --alt workers=1+rec-threads=4 --alt workers=2+rec-threads=4 --alt workers=3+rec-threads=4 \
  --alt workers=4+rec-threads=3 --alt workers=6+rec-threads=2
section "Det-Threads - screen100_light, nur Erkennung"
m "$A" --det-only 1 --vary det-threads=2,4,8,12
section "max-side - screen100_light"
m "$A" --vary max-side=2560,1920
section "min-width - screen100_light"
m "$A" --vary min-width=320,32
section "Server-Modelle - screen150_dark"
m "$C" --alt det=mobile+rec=latin --alt det=server+rec=latin --alt det=mobile+rec=server
