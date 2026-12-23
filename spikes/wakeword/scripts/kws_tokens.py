"""Turns keyword phrases into the BPE token lines sherpa-onnx KWS expects.

Usage: python -I scripts/kws_tokens.py <bpe.model> "HEY JARVIS" "HEY PILO" > keywords.txt
A phrase may carry options after a '|': "HEY PILO|:2.0 #0.3".
"""
import sys

import sentencepiece as spm

sys.stdout.reconfigure(encoding="utf-8")
sp = spm.SentencePieceProcessor(model_file=sys.argv[1])
for arg in sys.argv[2:]:
    phrase, _, opts = arg.partition("|")
    pieces = sp.encode(phrase.upper(), out_type=str)
    tag = "@" + phrase.strip().replace(" ", "_").lower()
    print(" ".join(pieces + opts.split() + [tag]))
