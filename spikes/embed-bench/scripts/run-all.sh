#!/usr/bin/env bash
# Reproduces the measurements in RESULTS.md (Git Bash on Windows ARM64).
# Prerequisites: scripts/download-models.sh, raw datasets in testdata/raw/
# (URLs in RESULTS.md), a venv in .venv with tokenizers, sentencepiece,
# pyarrow and transformers. Timing runs want an otherwise idle machine; each
# result records the CPU share other processes used ("foreign_load").
set -euo pipefail
cd "$(dirname "$0")/.."
py=./.venv/Scripts/python
bin=./target/release/embed-bench.exe

$py -I -X utf8 scripts/prepare_data.py "$(pwd)"
$py -I -X utf8 scripts/ref_tokens.py "$(pwd)"

# Tokenizers: one fresh process per implementation and model, so RAM deltas are clean.
tok_models="e5-small minilm-l12 gte-ml-base bge-m3 granite-97m-r2 embeddinggemma-300m embeddinggemma-2"
cmd //c "cargo build --release --features tk022-onig,kitoken 2>&1"
for imp in tokenizers-1.0 tokenizers-0.22 kitoken; do
  for m in $tok_models; do $bin tok --impl $imp --model $m --out-name "tok-$imp-$m"; done
done
$bin tok-v2
for m in e5-small granite-97m-r2 embeddinggemma-2; do
  $bin tok --impl tokenizers-1.0-v2 --model $m --out-name "tok-tokenizers-1.0-v2-$m"
done
cmd //c "cargo build --release --features tk022-fancy 2>&1"
for m in e5-small granite-97m-r2 embeddinggemma-2; do
  $bin tok --impl tokenizers-0.22 --model $m --out-name "tok-fancy022-$m"
done
cmd //c "cargo build --release 2>&1"

# Quality (embeddings are cached in out/emb/<model>/).
models="e5-small e5-small-q e5-small-fp32 minilm-l12 granite-97m-r2 granite-97m-r2-avx2 granite-97m-r2-fp32
        embeddinggemma-300m embeddinggemma-300m-q4 embeddinggemma-2 gte-ml-base bge-m3"
for m in $models; do $bin eval --model $m --threads 8; done
for m in e5-small granite-97m-r2 gte-ml-base embeddinggemma-300m embeddinggemma-2; do $bin vecfmt --model $m; done
for m in e5-small embeddinggemma-300m; do $bin hybrid --model $m; done
$bin agree --a e5-small --b e5-small-fp32
$bin agree --a e5-small-q --b e5-small-fp32
$bin agree --a granite-97m-r2 --b granite-97m-r2-fp32

# Speed: one process per model and thread count.
for m in e5-small-q e5-small e5-small-fp32 minilm-l12 granite-97m-r2 granite-97m-r2-fp32; do
  for t in 2 8; do $bin bench --model $m --threads $t --batch 1,8 --chunks 32; done
done
for m in embeddinggemma-300m-q4 embeddinggemma-2-q4 embeddinggemma-300m embeddinggemma-2 gte-ml-base bge-m3; do
  for t in 2 8; do $bin bench --model $m --threads $t --batch 1,8 --chunks 12; done
done
$bin bench --model e5-small-q --threads 2 --batch 1 --chunks 32 --eco 1
$bin bench --model e5-small-q --threads 2 --batch 1 --chunks 32 --arena 0
$bin bench --model embeddinggemma-300m-q4 --threads 2 --batch 1 --chunks 12 --eco 1

# Chunking, index and search.
$bin vault --notes 2000
$bin chunkeval --model e5-small --threads 4 --max 128,256,384,512 --header 1
$bin chunkeval --model e5-small --threads 4 --max 256 --header 0 --out-name e5-small-noheader
$bin chunkeval --model e5-small --threads 4 --max 256 --overlap 1 --out-name e5-small-overlap
$bin index --model e5-small-q --threads 4 --batch 1 --format i8
$bin index --model embeddinggemma-300m-q4 --threads 4 --batch 1 --format i8
$bin search --dims 384,768 --n 10000,100000

python -X utf8 scripts/tables.py "$(pwd)"
