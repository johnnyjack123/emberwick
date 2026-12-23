#!/usr/bin/env bash
# Downloads the candidate models listed in models.tsv into ../models/<dir>/ and
# appends "<sha256>  <dir>/<file>  <url>" to ../models/SHA256SUMS.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../models"
mkdir -p "$out"
only="${1:-}"
grep -v '^#' "$here/models.tsv" | while IFS=$'\t' read -r dir repo rev file dest; do
  [ -z "$dir" ] && continue
  [ -n "$only" ] && [ "$only" != "$dir" ] && continue
  dest="${dest:-$(basename "$file")}"
  mkdir -p "$out/$dir"
  url="https://huggingface.co/$repo/resolve/$rev/$file"
  if [ ! -s "$out/$dir/$dest" ]; then
    echo "GET $url"
    curl -sfL --retry 3 -o "$out/$dir/$dest.part" "$url"
    mv "$out/$dir/$dest.part" "$out/$dir/$dest"
  fi
  sum=$(sha256sum "$out/$dir/$dest" | cut -d' ' -f1)
  echo "$sum  $dir/$dest  $url" >> "$out/SHA256SUMS"
done
