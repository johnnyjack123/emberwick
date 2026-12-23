"""Test files for the WIC timings: python -I make_large.py TESTDATA

- large-12mp-{1,2}.jpg: 4032x3024 (a 12 MP phone photo), upscaled from XM3600
  images with mild noise so the JPEG has realistic entropy (~4-6 MB).
- large-48mp.jpg: 8064x6048, like a 48 MP sensor without pixel binning.
- orient6.jpg: a 640x480 image stored sideways with EXIF orientation 6
  (rotate 90 degrees clockwise to display), as phones write it.
"""
import os
import sys

import numpy as np
from PIL import Image

td = sys.argv[1]
src = os.path.join(td, "images")
out = os.path.join(td, "large")
os.makedirs(out, exist_ok=True)
files = sorted(os.listdir(src))
rng = np.random.default_rng(1)


def noisy(im, size):
    big = im.resize(size, Image.BICUBIC)
    a = np.asarray(big).astype(np.int16)
    a = np.clip(a + rng.normal(0, 6, a.shape), 0, 255).astype(np.uint8)
    return Image.fromarray(a)


for k, (name, size) in enumerate([("large-12mp-1.jpg", (4032, 3024)), ("large-12mp-2.jpg", (4032, 3024)), ("large-48mp.jpg", (8064, 6048))]):
    im = Image.open(os.path.join(src, files[k * 100])).convert("RGB")
    noisy(im, size).save(os.path.join(out, name), quality=92)

im = Image.open(os.path.join(src, files[5])).convert("RGB").resize((640, 480))
exif = Image.Exif()
exif[0x0112] = 6
im.transpose(Image.ROTATE_90).save(os.path.join(out, "orient6.jpg"), quality=90, exif=exif.tobytes())
for f in sorted(os.listdir(out)):
    print(f, os.path.getsize(os.path.join(out, f)))
