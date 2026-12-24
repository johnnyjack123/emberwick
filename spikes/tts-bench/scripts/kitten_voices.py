"""Kitten TTS 2 voice packs (.npz) -> raw little-endian f32 files for src/kitten.rs.

Usage: python -I scripts/kitten_voices.py <models>/kitten-nano
Writes voices_raw/<lang>_<voice>.f32 (510 x 256 floats each).
"""

import os
import sys

import numpy as np


def main():
    model_dir = sys.argv[1]
    out = os.path.join(model_dir, "voices_raw")
    os.makedirs(out, exist_ok=True)
    for lang in ("de", "en"):
        # allow_pickle=False: the packs are plain arrays, nothing to execute.
        with np.load(os.path.join(model_dir, f"voices_{lang}.npz"), allow_pickle=False) as z:
            for key in z.files:
                np.ascontiguousarray(z[key].astype("<f4")).tofile(os.path.join(out, f"{lang}_{key}.f32"))
    print(sorted(os.listdir(out)))


if __name__ == "__main__":
    main()
