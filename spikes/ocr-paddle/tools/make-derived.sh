#!/usr/bin/env bash
# Derives the scan and selection test images from the clean synthetic data
# (run tools/gen-testdata.ps1 first, then cargo build --release).
set -euo pipefail
cd "$(dirname "$0")/.."
E=./target/release/ocr-paddle.exe
mkdir -p testdata/scan testdata/crop
$E scan testdata/scan_clean/scan300_times.png --out testdata/scan/scan300_rot1_q75.jpg --angle 1.0 --blur 0.6 --noise 5 --jpeg 75 --seed 11
$E scan testdata/scan_clean/scan300_times.png --out testdata/scan/scan300_rot-2.5_q55.jpg --angle -2.5 --blur 1.0 --noise 8 --jpeg 55 --seed 12
$E scan testdata/scan_clean/scan200_arial.png --out testdata/scan/scan200_rot1.5_q70.jpg --angle 1.5 --blur 0.6 --noise 6 --jpeg 70 --seed 13
$E scan testdata/scan_clean/scan200_arial.png --out testdata/scan/scan200_rot-3_q50.jpg --angle -3.0 --blur 0.9 --noise 10 --jpeg 50 --seed 14
$E crop testdata/screen/screen100_light.png --rect 280,300,900,300 --out testdata/crop/screen100_sel900x300.png
$E crop testdata/screen/screen150_dark.png --rect 400,600,1000,400 --out testdata/crop/screen150_sel1000x400.png
