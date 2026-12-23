"""Keeps the Open Images label rows of the XM3600 images.

Reads a label CSV on stdin (ImageID,Source,LabelName,Confidence), writes the
matching rows (with header) to the output file. Used to stream the 2.7 GB train
file through curl without storing it:

    curl -sL .../oidv7-train-annotations-human-imagelabels.csv | python -I filter_labels.py attributions.csv out.csv
"""
import csv
import sys

attributions, out = sys.argv[1], sys.argv[2]
with open(attributions, newline="", encoding="utf-8") as f:
    ids = {row["ImageID"] for row in csv.DictReader(f)}

stdin = open(sys.stdin.fileno(), "r", encoding="utf-8", newline="")
header = stdin.readline()
kept = seen = 0
with open(out, "w", encoding="utf-8", newline="") as o:
    o.write(header)
    for line in stdin:
        seen += 1
        if line[:16] in ids:
            o.write(line)
            kept += 1
print(f"{seen} rows read, {kept} kept", file=sys.stderr)
