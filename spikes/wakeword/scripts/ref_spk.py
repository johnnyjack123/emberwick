"""Reference check: sherpa-onnx speaker embedding for a WAV (first values and
cosine between two files), to compare with `wakeword spk-embed`.

Usage: python -I scripts/ref_spk.py <model.onnx> <a.wav> <b.wav>
"""
import sys

import numpy as np
import sherpa_onnx
import soundfile as sf

ext = sherpa_onnx.SpeakerEmbeddingExtractor(sherpa_onnx.SpeakerEmbeddingExtractorConfig(model=sys.argv[1], num_threads=1))


def emb(path):
    x, sr = sf.read(path, dtype="float32")
    s = ext.create_stream()
    s.accept_waveform(sr, x)
    s.input_finished()
    e = np.array(ext.compute(s))
    return e / np.linalg.norm(e)


a, b = emb(sys.argv[2]), emb(sys.argv[3])
print("first", np.round(a[:8], 4).tolist())
print(f"cosine {float(a @ b):.4f}")
