#!/usr/bin/env bash
# Runs all engines measured in Rust (one process each, so memory figures are
# clean), then scores every run with Parakeet.
# Usage: TTS_BENCH_DATA=<main checkout>/spikes/tts-bench scripts/run-rust.sh
set -u
cd "$(dirname "$0")/.."
B=./target/release/tts-bench.exe
run() { label=$1; shift; "$B" run --label "$label" "$@" 2>&1 | sed "s/^/[$label] /"; "$B" asr --label "$label" 2>&1 | sed "s/^/[$label] /"; }
for v in Katja Hedda Stefan; do run "winrt_$v" --engine "winrt:$v"; done
for v in Zira David Mark Hazel George Susan; do run "winrt_$v" --engine "winrt:$v"; done
for v in de_DE-thorsten-medium de_DE-thorsten-high de_DE-kerstin-medium de_DE-eva_k-x_low de_DE-ramona-low; do run "piper_${v#de_DE-}" --engine "piper:$v"; done
run piper_thorsten_emotional-neutral --engine piper:de_DE-thorsten_emotional-medium:neutral
run piper_mls-medium --engine piper:de_DE-mls-medium
run piper-lex_thorsten-medium --engine piper-lex:de_DE-thorsten-medium
for v in en_GB-cori-high en_US-ljspeech-high en_US-kristin-medium en_US-joe-medium en_GB-northern_english_male-medium en_US-lessac-medium; do run "piper_${v}" --engine "piper:$v"; done
# Kitten TTS 2 nano (voices converted once with scripts/kitten_voices.py).
run kitten-lex_Anna --engine kitten-lex:Anna
run kitten-rs_Anna --engine kitten:Anna --sets first,wer
for v in Mia Lukas Paul; do run "kitten-lex_$v" --engine "kitten-lex:$v" --sets wer,samples; done
# Thread scaling for the default candidate.
for t in 1 2; do run "piper_thorsten-medium_t$t" --engine piper:de_DE-thorsten-medium --threads $t --sets first,wer; done
