#!/bin/bash
# Gathers the exact MSYS2 source packages of the libraries in the Windows
# bundle (listed in target/windows/sources.txt by bundle.sh) into
# target/windows/inkpdf-<version>-windows-sources.tar, to attach to a
# release next to the zip: the GPL and LGPL ask that whoever passes the
# programs on also offers their source.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT=target/windows
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[[ -f $OUT/sources.txt ]] || { echo "run build.sh first (no $OUT/sources.txt)" >&2; exit 1; }
mkdir -p "$OUT/sources"
while read -r url; do
    [[ -z $url ]] && continue
    file="$OUT/sources/$(basename "$url")"
    [[ -s $file ]] || curl -fL --retry 3 -o "$file" "$url"
done < "$OUT/sources.txt"
tar -cf "$OUT/inkpdf-$VERSION-windows-sources.tar" -C "$OUT" sources
du -sh "$OUT/inkpdf-$VERSION-windows-sources.tar"
