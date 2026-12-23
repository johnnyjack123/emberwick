"""Reference check: openWakeWord (Python package, ONNX) scores for a WAV,
to compare with `wakeword oww-trace`.

Usage: python -I scripts/ref_oww.py <models/oww> <file.wav> [word.onnx]
"""
import sys

import numpy as np
import soundfile as sf
from openwakeword.model import Model

models, wav = sys.argv[1], sys.argv[2]
word = sys.argv[3] if len(sys.argv) > 3 else "hey_jarvis_v0.1.onnx"
m = Model(wakeword_models=[f"{models}/{word}"], inference_framework="onnx",
          melspec_model_path=f"{models}/melspectrogram.onnx", embedding_model_path=f"{models}/embedding_model.onnx")
x, sr = sf.read(wav, dtype="int16")
assert sr == 16000
name = list(m.models.keys())[0]
best = (0.0, 0)
for i in range(0, len(x) - 1280 + 1, 1280):
    s = float(m.predict(x[i:i + 1280])[name])
    if s >= 0.01:
        print(f"{(i // 1280 + 1) * 0.08:7.2f} s  {s:.4f}")
    if s > best[0]:
        best = (s, i // 1280)
print(f"max {best[0]:.4f} at {(best[1] + 1) * 0.08:.2f} s")
