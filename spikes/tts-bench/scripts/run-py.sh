#!/usr/bin/env bash
# Runs the engines that only have Python reference implementations (one
# process each), then scores every run with Parakeet like the Rust engines.
# Usage: PY=<venv python> TTS_BENCH_DATA=<main checkout>/spikes/tts-bench scripts/run-py.sh [label-filter]
set -u
cd "$(dirname "$0")/.."
B=./target/release/tts-bench.exe
D=$TTS_BENCH_DATA
mkdir -p "$D/out/jobs"
# Keep existing job lists, so later runs read exactly the same segments.
for l in de en; do [ -s "$D/out/jobs/jobs_$l.json" ] || "$B" texts --lang $l > "$D/out/jobs/jobs_$l.json"; done
run() {
  label=$1 lang=$2; shift 2
  case "$label" in *${FILTER:-}*) ;; *) return ;; esac
  "$PY" -X utf8 -I scripts/py_bench.py --jobs "$D/out/jobs/jobs_$lang.json" --data "$D" --label "$label" "$@" 2>&1 | grep -v "^  " | sed "s/^/[$label] /"
  "$B" asr --label "$label" 2>&1 | sed "s/^/[$label] /"
}
FILTER=${1:-}
run kokoro-de_df_kerstin de --engine kokoro-de:df_kerstin
run kitten_Lena de --engine kitten:Lena
run kitten_Jonas de --engine kitten:Jonas
run supertonic_M1_de de --engine supertonic:M1
run supertonic_F1_de de --engine supertonic:F1
run supertonic_M1_de_4steps de --engine supertonic:M1:4 --sets first,wer,samples
run kitten-nano_Anna de --engine kitten-nano:Anna
# Lexicon phonemes instead of espeak-ng (list from `tts-bench lexphon`).
[ -s "$D/out/jobs/lex_de.json" ] || "$B" lexphon --jobs "$D/out/jobs/jobs_de.json" > "$D/out/jobs/lex_de.json"
run kitten-nano-lex_Anna de --engine kitten-nano-lex:Anna --sets first,wer,text,samples
run kokoro_af_heart en --engine kokoro:af_heart
run kokoro_af_heart_q en --engine kokoro:af_heart:q
run kokoro_bf_emma en --engine kokoro:bf_emma
run kitten_Eleanor en --engine kitten:Eleanor
run kitten-nano_Eleanor en --engine kitten-nano:Eleanor
run supertonic_F1_en en --engine supertonic:F1
# Chatterbox runs at RTF ~4 here: no text sets, German reference voice only for the WER sentences.
run chatterbox_default_en en --engine "chatterbox:$D/models/refvoices/chatterbox_default.wav" --sets first,wer,samples
run chatterbox_default_de de --engine "chatterbox:$D/models/refvoices/chatterbox_default.wav" --sets first,wer,samples
run chatterbox_mls140_de de --engine "chatterbox:$D/models/refvoices/mls_de_140.wav" --sets wer
