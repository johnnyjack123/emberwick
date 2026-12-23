"""Turns the downloaded XM3600 and Open Images files into the spike's test data.

    python -I prepare_data.py images   TESTDATA   (images.tgz -> images/<id>.jpg, max 512 px)
    python -I prepare_data.py captions TESTDATA   (captions.zip -> xm3600.jsonl, de + en only)
    python -I prepare_data.py labels   TESTDATA   (dl-oi/labels-*.csv -> labels.csv + label_stats.tsv)

TESTDATA holds dl-xm3600/ (images.tgz, captions.zip, image_attributions.csv) and
dl-oi/ (filtered label CSVs, oidv7-class-descriptions.csv).
"""
import collections
import csv
import io
import json
import os
import sys
import tarfile
import zipfile

MAX_SIDE = 512


def images(td):
    from PIL import Image

    out = os.path.join(td, "images")
    os.makedirs(out, exist_ok=True)
    n = 0
    with tarfile.open(os.path.join(td, "dl-xm3600", "images.tgz"), "r:gz") as tar:
        for m in tar:
            if not m.isfile() or not m.name.endswith(".jpg"):
                continue
            name = os.path.basename(m.name)
            if len(name) != 20 or any(c not in "0123456789abcdef" for c in name[:16]):
                raise SystemExit(f"unexpected member {m.name}")
            im = Image.open(io.BytesIO(tar.extractfile(m).read())).convert("RGB")
            w, h = im.size
            s = MAX_SIDE / max(w, h)
            if s < 1:
                im = im.resize((round(w * s), round(h * s)), Image.LANCZOS)
            im.save(os.path.join(out, name), quality=90)
            n += 1
    print(f"{n} images -> {out}")


def captions(td):
    keep = []
    with zipfile.ZipFile(os.path.join(td, "dl-xm3600", "captions.zip")) as z:
        with z.open("captions.jsonl") as f:
            for line in io.TextIOWrapper(f, encoding="utf-8"):
                d = json.loads(line)
                keep.append({"id": d["image/key"], "locale": d["image/locale"], "de": d["de"]["caption"], "en": d["en"]["caption"]})
    with open(os.path.join(td, "xm3600.jsonl"), "w", encoding="utf-8") as o:
        for d in keep:
            o.write(json.dumps(d, ensure_ascii=False) + "\n")
    nde = sum(len(d["de"]) for d in keep)
    nen = sum(len(d["en"]) for d in keep)
    print(f"{len(keep)} images, {nde} German and {nen} English captions")


def labels(td):
    names = {}
    with open(os.path.join(td, "dl-oi", "oidv7-class-descriptions.csv"), encoding="utf-8", newline="") as f:
        for row in csv.DictReader(f):
            names[row["LabelName"]] = row["DisplayName"]
    rows = []
    for split in ("train", "val", "test"):
        with open(os.path.join(td, "dl-oi", f"labels-{split}.csv"), encoding="utf-8", newline="") as f:
            for row in csv.DictReader(f):
                rows.append((row["ImageID"], row["LabelName"], int(float(row["Confidence"])), row["Source"]))
    # Several sources can verify the same label; a human "no" wins over a "yes"
    # only if no human said yes, so take the max per (image, label).
    best = {}
    for img, lab, conf, _ in rows:
        best[(img, lab)] = max(best.get((img, lab), 0), conf)
    with open(os.path.join(td, "labels.csv"), "w", encoding="utf-8", newline="") as o:
        w = csv.writer(o)
        w.writerow(["ImageID", "LabelName", "Confidence"])
        for (img, lab), conf in sorted(best.items()):
            w.writerow([img, lab, conf])
    pos = collections.Counter(lab for (img, lab), c in best.items() if c == 1)
    neg = collections.Counter(lab for (img, lab), c in best.items() if c == 0)
    imgs = {img for img, _ in best}
    with open(os.path.join(td, "label_stats.tsv"), "w", encoding="utf-8", newline="") as o:
        o.write("label\tname\tpositives\tnegatives\n")
        for lab, p in pos.most_common():
            o.write(f"{lab}\t{names.get(lab, '?')}\t{p}\t{neg[lab]}\n")
    print(f"{len(imgs)} images with labels, {len(best)} verified (image, label) pairs, "
          f"{sum(pos.values())} positive, {len(pos)} labels with >= 1 positive, "
          f"{sum(1 for p in pos.values() if p >= 5)} with >= 5")


if __name__ == "__main__":
    {"images": images, "captions": captions, "labels": labels}[sys.argv[1]](sys.argv[2])
