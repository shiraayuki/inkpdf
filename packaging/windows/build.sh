#!/bin/bash
# Builds the Windows bundle of inkpdf (see bundle.sh) in a container, with
# podman: target/windows/inkpdf-windows-x86_64.zip. Extra arguments go to
# bundle.sh (--smoke: also start it once under Wine and take a screenshot).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
podman build -t inkpdf-win-build -f "$here/Containerfile" "$here"
podman volume exists inkpdf-cargo || podman volume create inkpdf-cargo >/dev/null
podman run --rm -v "$repo":/src:Z -v inkpdf-cargo:/opt/cargo/registry \
    inkpdf-win-build bash /src/packaging/windows/bundle.sh "$@"
