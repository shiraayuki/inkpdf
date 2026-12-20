#!/bin/bash
# Builds inkpdf for Windows and gathers it, with every DLL and data file
# GTK needs there, into target/windows/inkpdf/ (bin/, lib/, share/, etc/ -
# GTK finds its data relative to its DLLs), zipped as
# target/windows/inkpdf-windows-x86_64.zip. Runs inside the image that
# `Containerfile` describes; `build.sh` starts it.
#
#   bundle.sh           build and bundle, and build the installer
#                       (target/windows/inkpdf-setup-x86_64.exe)
#   bundle.sh --smoke   then start the bundle once under Wine and Xvfb and
#                       save a screenshot (target/windows/smoke.png)
set -euo pipefail

TARGET=x86_64-pc-windows-gnullvm
SYSROOT=/msys/clang64
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/src/target/windows-cross}
OUT=/src/target/windows
DIST=$OUT/inkpdf
export WINEPREFIX=/tmp/wine WINEDEBUG=-all
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' /src/Cargo.toml | head -1)

cargo build --release --target "$TARGET"

rm -rf "$DIST"
mkdir -p "$DIST/bin" "$DIST/lib" "$DIST/share" "$DIST/etc"
cp "$CARGO_TARGET_DIR/$TARGET/release/inkpdf.exe" "$DIST/bin/"

# gdk-pixbuf's loaders (pictures put on a page are decoded with them).
LOADERS=lib/gdk-pixbuf-2.0/2.10.0/loaders
mkdir -p "$DIST/$LOADERS"
cp "$SYSROOT/$LOADERS"/*.dll "$DIST/$LOADERS/"

# Every DLL the exe, the loaders and those DLLs import that the sysroot
# has, found case-insensitively; the others are Windows' own.
declare -A have seen
for f in "$SYSROOT"/bin/*.dll; do
    name=$(basename "$f")
    have[${name,,}]=$f
done
queue=("$DIST/bin/inkpdf.exe" "$DIST/$LOADERS"/*.dll)
while ((${#queue[@]})); do
    file=${queue[0]}
    queue=("${queue[@]:1}")
    while read -r dll; do
        key=${dll,,}
        [[ -n ${seen[$key]:-} ]] && continue
        seen[$key]=1
        src=${have[$key]:-}
        [[ -z $src ]] && continue
        cp "$src" "$DIST/bin/"
        queue+=("$DIST/bin/$(basename "$src")")
    done < <(llvm-objdump -p "$file" | sed -n 's/^\s*DLL Name: //p')
done

# The loaders' list, with paths relative to the bundle, made by
# gdk-pixbuf's own tool from inside it.
cp "$SYSROOT/bin/gdk-pixbuf-query-loaders.exe" "$DIST/bin/"
(cd "$DIST" && wine bin/gdk-pixbuf-query-loaders.exe > "$DIST/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache")
rm "$DIST/bin/gdk-pixbuf-query-loaders.exe"

# GTK's settings schemas (the file chooser needs them), compiled.
mkdir -p "$DIST/share/glib-2.0/schemas"
cp "$SYSROOT"/share/glib-2.0/schemas/org.gtk.gtk4.*.gschema.xml "$DIST/share/glib-2.0/schemas/"
glib-compile-schemas "$DIST/share/glib-2.0/schemas"

# Icons: GTK's theme, with its lookup cache, and inkpdf's own tool icons
# where the app looks for them (bin/../share/inkpdf/icons).
mkdir -p "$DIST/share/icons"
cp -r "$SYSROOT/share/icons/Adwaita" "$SYSROOT/share/icons/hicolor" "$DIST/share/icons/"
for theme in Adwaita hicolor; do
    (cd "$DIST" && wine "$SYSROOT/bin/gtk4-update-icon-cache.exe" -q -f "share\\icons\\$theme" || true)
done
mkdir -p "$DIST/share/inkpdf"
cp -r /src/data/icons "$DIST/share/inkpdf/icons"

# fontconfig's settings (GTK lays out text with it, also on Windows).
cp -r "$SYSROOT/etc/fonts" "$DIST/etc/"

cp /src/LICENSE "$DIST/"
cp /src/packaging/windows/README.txt "$DIST/"
cp /src/packaging/windows/inkpdf-perf.bat /src/packaging/windows/inkpdf-selftest.bat "$DIST/"

# The licenses of everything in the bundle and where the sources are
# (notices.py); sources.txt lists the source packages for a release
# (fetch-sources.sh).
cargo metadata --format-version 1 --filter-platform "$TARGET" --manifest-path /src/Cargo.toml > "$OUT/cargo-metadata.json"
python3 /src/packaging/windows/notices.py "$DIST" "$SYSROOT" "$OUT/cargo-metadata.json" "$VERSION"

rm -f "$OUT/inkpdf-windows-x86_64.zip"
(cd "$OUT" && python3 -m zipfile -c inkpdf-windows-x86_64.zip inkpdf)

# The installer (inkpdf.iss), next to the zip.
rm -f "$OUT/inkpdf-setup-x86_64.exe"
WINEPREFIX=$ISCC_PREFIX wine 'C:\iss\ISCC.exe' /Q "/DAppVersion=$VERSION" "/DBundleDir=Z:$DIST" "/OZ:$OUT" \
    'Z:\src\packaging\windows\inkpdf.iss'
du -sh "$DIST" "$OUT/inkpdf-windows-x86_64.zip" "$OUT/inkpdf-setup-x86_64.exe"

if [[ ${1:-} == --smoke ]]; then
    Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
    xvfb=$!
    sleep 2
    export DISPLAY=:99 INKPDF_PERF="Z:$OUT/smoke-perf.log"
    wineboot -i >/dev/null 2>&1 || true
    # Windows' everyday fonts, played by free ones with the same metrics.
    fonts="$WINEPREFIX/drive_c/windows/Fonts"
    lib=/usr/share/fonts/liberation
    for pair in arial:LiberationSans-Regular arialbd:LiberationSans-Bold ariali:LiberationSans-Italic \
        times:LiberationSerif-Regular timesbd:LiberationSerif-Bold cour:LiberationMono-Regular \
        consola:LiberationMono-Regular segoeui:LiberationSans-Regular segoeuib:LiberationSans-Bold; do
        cp "$lib/${pair#*:}.ttf" "$fonts/${pair%%:*}.ttf"
    done
    # A PDF to open, if one was put at target/windows/smoke.pdf.
    pdf=()
    [[ -f $OUT/smoke.pdf ]] && pdf=("Z:$OUT/smoke.pdf")
    (cd "$DIST" && wine bin/inkpdf.exe "${pdf[@]}" > "$OUT/smoke.log" 2>&1 &)
    sleep "${SMOKE_SECONDS:-40}"
    xwd -root -silent | magick xwd:- "$OUT/smoke.png"
    wineserver -k || true
    kill $xvfb || true
    echo "smoke screenshot: $OUT/smoke.png"
fi
