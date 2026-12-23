"""Reference check: sherpa-onnx (Python wheel) keyword spotter on a WAV, to
compare with `wakeword kws-trace`.

Usage: python -I scripts/ref_kws.py <model dir> <keywords.txt> <file.wav> [threshold] [boost]
"""
import sys

import numpy as np
import sherpa_onnx
import soundfile as sf

d, kw, wav = sys.argv[1:4]
th = float(sys.argv[4]) if len(sys.argv) > 4 else 0.25
boost = float(sys.argv[5]) if len(sys.argv) > 5 else 1.0
suffix = "epoch-12-avg-2-chunk-16-left-64.int8.onnx"
k = sherpa_onnx.KeywordSpotter(tokens=f"{d}/tokens.txt", encoder=f"{d}/encoder-{suffix}", decoder=f"{d}/decoder-{suffix}",
                               joiner=f"{d}/joiner-{suffix}", keywords_file=kw, num_threads=1,
                               keywords_score=boost, keywords_threshold=th, num_trailing_blanks=1, provider="cpu")
x, sr = sf.read(wav, dtype="float32")
x = np.concatenate([x, np.zeros(int(0.66 * sr), np.float32)])
s = k.create_stream()
for i in range(0, len(x), 1600):
    s.accept_waveform(sr, x[i:i + 1600])
    while k.is_ready(s):
        k.decode_stream(s)
        r = k.get_result(s)
        if r:
            print(f"fed {(i + 1600) / sr:.2f} s  {r}")
            k.reset_stream(s)
