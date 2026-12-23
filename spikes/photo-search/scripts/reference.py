"""Reference image embeddings with the Hugging Face preprocessing (PIL), to
check the Rust/WIC path: python -I reference.py MODEL_ONNX IDS_FILE RUST_BIN IMAGES SIZE

SigLIP: resize to SIZE x SIZE with PIL bilinear (resample=2), x/255, (x-0.5)/0.5.
Prints the cosine between the reference and the Rust embedding per image.
"""
import struct
import sys

import numpy as np
import onnxruntime as ort
from PIL import Image

model, ids_file, rust_bin, images, size = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], int(sys.argv[5])
ids = open(ids_file, encoding="utf-8").read().split()
with open(rust_bin, "rb") as f:
    n, d = struct.unpack("<II", f.read(8))
    rust = np.frombuffer(f.read(), dtype="<f4").reshape(n, d)
s = ort.InferenceSession(model, providers=["CPUExecutionProvider"])
inp = s.get_inputs()[0].name
cos = []
for i, id_ in enumerate(ids):
    im = Image.open(f"{images}/{id_}.jpg").convert("RGB").resize((size, size), Image.BILINEAR)
    x = (np.asarray(im).astype(np.float32) / 255.0 - 0.5) / 0.5
    x = x.transpose(2, 0, 1)[None]
    out = dict(zip([o.name for o in s.get_outputs()], s.run(None, {inp: x})))
    e = out.get("pooler_output", list(out.values())[-1])[0]
    e = e / np.linalg.norm(e)
    cos.append(float(e @ rust[i]))
print(f"cosine reference vs. Rust: min {min(cos):.4f}  mean {np.mean(cos):.4f}  ({len(cos)} images)")
