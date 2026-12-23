"""Fetch background noise: channel 1 of several DEMAND environments (CC BY 4.0).

Each DEMAND zip holds 16 microphone channels (~100 MB); HTTP range requests
let zipfile read only ch01.wav (~10 MB per environment).

Usage: python -I scripts/fetch_noise.py --out testdata/noise
"""

import argparse
import io
import pathlib
import urllib.request
import zipfile

BASE = "https://zenodo.org/records/1227121/files/{env}_16k.zip?download=1"
# Test environments (home/office/street) and separate ones for training.
TEST = ["DKITCHEN", "DLIVING", "DWASHING", "OOFFICE", "OMEETING", "PCAFETER", "STRAFFIC", "TCAR"]
TRAIN = ["PRESTO", "PSTATION", "TMETRO", "NPARK", "OHALLWAY", "TBUS"]


class HttpRangeFile(io.RawIOBase):
    def __init__(self, url):
        self.url = url
        req = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "wakeword-spike"})
        with urllib.request.urlopen(req, timeout=60) as r:
            self.size = int(r.headers["Content-Length"])
        self.pos = 0

    def seekable(self):
        return True

    def readable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, off, whence=0):
        self.pos = {0: off, 1: self.pos + off, 2: self.size + off}[whence]
        return self.pos

    def readinto(self, b):
        if self.pos >= self.size:
            return 0
        end = min(self.pos + len(b), self.size) - 1
        req = urllib.request.Request(self.url, headers={"Range": f"bytes={self.pos}-{end}", "User-Agent": "wakeword-spike"})
        with urllib.request.urlopen(req, timeout=120) as r:
            data = r.read()
        b[: len(data)] = data
        self.pos += len(data)
        return len(data)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default="testdata/noise")
    args = ap.parse_args()
    out = pathlib.Path(args.out)
    for split, envs in (("test", TEST), ("train", TRAIN)):
        (out / split).mkdir(parents=True, exist_ok=True)
        for env in envs:
            dst = out / split / f"{env}.wav"
            if dst.exists():
                continue
            f = io.BufferedReader(HttpRangeFile(BASE.format(env=env)), buffer_size=1 << 20)
            with zipfile.ZipFile(f) as z:
                name = next(n for n in z.namelist() if n.endswith("ch01.wav"))
                dst.write_bytes(z.read(name))
            print(env, dst.stat().st_size)


if __name__ == "__main__":
    main()
