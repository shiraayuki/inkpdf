#!/usr/bin/env python3
"""Puts the licenses and source pointers for everything in the Windows
bundle into it, so the bundle can be passed on as the licenses ask.

    notices.py DIST SYSROOT CARGO_METADATA_JSON VERSION

- Every file in DIST that came from MSYS2 is traced to its package through
  pacman's database. share/licenses/PACKAGES.txt lists those packages with
  version, license and the URL of their exact source package; the
  packages' own license files go to share/licenses/msys2/<package>/, and
  the text of every license they name to share/licenses/spdx/.
- The Rust crates linked into inkpdf.exe, with their license texts, go to
  share/licenses/RUST-CRATES.txt.
- COPYING (the GPL, version 3, which the bundle as a whole comes under, as
  it includes poppler), NOTICE.txt (what is under which license) and
  SOURCE.txt (where the sources are) go to the bundle's top.
- sources.txt (next to DIST) lists the source package URLs, for
  fetch-sources.sh to gather for a release.
"""

import json
import re
import shutil
import sys
from pathlib import Path

PREFIX = "mingw-w64-clang-x86_64-"
SOURCES_URL = "https://repo.msys2.org/mingw/sources/"
SPDX = Path("/opt/spdx-licenses")
REPO = "https://github.com/shiraayuki/inkpdf"
# Pre-SPDX license names some MSYS2 packages give, and their SPDX text.
LEGACY = {"GPL2": "GPL-2.0"}


def read_desc(path):
    """pacman's desc/files format: %KEY% lines, each followed by values."""
    fields, key = {}, None
    for line in path.read_text().splitlines():
        if line.startswith("%") and line.endswith("%"):
            key = line.strip("%")
            fields[key] = []
        elif line and key:
            fields[key].append(line)
    return fields


def msys2_packages(sysroot):
    """{path below the MSYS2 root: package} and {package: desc fields}."""
    db = sysroot.parent / "var/lib/pacman/local"
    owner, packages = {}, {}
    for entry in sorted(db.iterdir()):
        if not entry.is_dir():
            continue
        desc = read_desc(entry / "desc")
        name = desc["NAME"][0]
        packages[name] = desc
        for path in read_desc(entry / "files").get("FILES", []):
            owner[path] = name
    return owner, packages


def license_ids(expression):
    """The SPDX identifiers in a license expression, as Cargo writes them
    or MSYS2 does ("spdx:MIT AND Zlib"). "custom..." and "LicenseRef-..."
    have no SPDX text; they are covered by the package's own license
    files."""
    ids = set()
    for part in re.split(r"\s+AND\s+", expression):
        part = part.split("spdx:")[-1]
        if part.startswith(("custom", "LicenseRef-")):
            continue
        ids.update(re.findall(r"[A-Za-z0-9][A-Za-z0-9.+-]*", part))
    return sorted(ids - {"AND", "OR", "WITH"})


def rust_crates(metadata):
    """The crates linked into the program: the root's normal dependencies,
    followed through, for the platform the metadata was filtered for."""
    meta = json.loads(Path(metadata).read_text())
    by_id = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]
    seen, queue = set(), [root]
    while queue:
        node = nodes[queue.pop()]
        for dep in node["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]) and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                queue.append(dep["pkg"])
    return sorted((by_id[i] for i in seen), key=lambda p: (p["name"], p["version"]))


def main():
    dist, sysroot, metadata, version = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], sys.argv[4]
    licenses = dist / "share/licenses"
    licenses.mkdir(parents=True, exist_ok=True)

    # --- MSYS2 packages behind the bundled files
    owner, packages = msys2_packages(sysroot)
    root_name = sysroot.name  # clang64
    used = set()
    for file in dist.rglob("*"):
        if file.is_file():
            below = f"{root_name}/{file.relative_to(dist).as_posix()}"
            if below in owner:
                used.add(owner[below])

    rows, urls, ids = [], [], set()
    for name in sorted(used):
        desc = packages[name]
        short = name.removeprefix(PREFIX)
        version_ = desc["VERSION"][0]
        base = desc.get("BASE", [name])[0]
        license_ = " AND ".join(desc.get("LICENSE", ["unknown"]))
        url = f"{SOURCES_URL}{base}-{version_}.src.tar.zst"
        rows.append(f"{short} {version_}\n  license: {license_}\n  source:  {url}\n")
        urls.append(url)
        ids.update(license_ids(license_))
        own = sysroot / "share/licenses" / short
        if own.is_dir():
            shutil.copytree(own, licenses / "msys2" / short, dirs_exist_ok=True)
    (licenses / "PACKAGES.txt").write_text(
        "The MSYS2 packages (https://www.msys2.org/) the files of this bundle come\n"
        "from, with their licenses and the exact source each was built from.\n"
        "License texts: msys2/<package>/ where the package ships its own, and\n"
        "spdx/<license>.txt for every license named here.\n\n" + "\n".join(rows)
    )
    (dist.parent / "sources.txt").write_text("\n".join(sorted(set(urls))) + "\n")

    # --- Rust crates
    crates = rust_crates(metadata)
    parts = []
    for crate in crates:
        if crate["name"] == "inkpdf":
            continue
        license_ = crate.get("license") or "see below"
        ids.update(license_ids(crate.get("license") or ""))
        texts = []
        folder = Path(crate["manifest_path"]).parent
        for file in sorted(folder.iterdir()):
            if re.match(r"(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT)", file.name, re.I) and file.is_file():
                texts.append(f"--- {file.name}\n{file.read_text(errors='replace').strip()}\n")
        parts.append(f"=== {crate['name']} {crate['version']} ({license_})\n" + "\n".join(texts))
    (licenses / "RUST-CRATES.txt").write_text(
        "The Rust crates built into inkpdf.exe, with their license files.\n\n" + "\n\n".join(parts) + "\n"
    )

    spdx_out = licenses / "spdx"
    spdx_out.mkdir(exist_ok=True)
    missing = []
    for spdx_id in sorted(ids):
        # Old identifiers ("GPL-2.0") have their text under deprecated_,
        # and a few packages still give pre-SPDX names.
        name = LEGACY.get(spdx_id, spdx_id)
        text = next((t for t in (SPDX / f"{name}.txt", SPDX / f"deprecated_{name}.txt") if t.is_file()), None)
        if text:
            shutil.copy(text, spdx_out / f"{spdx_id}.txt")
        else:
            missing.append(spdx_id)

    # --- the bundle's top
    shutil.copy(SPDX / "GPL-3.0-only.txt", dist / "COPYING")
    (dist / "NOTICE.txt").write_text(
        f"""inkpdf {version} for Windows
{'=' * (len(version) + 20)}

inkpdf's own code is licensed under the MIT license (LICENSE).

This bundle also contains poppler, licensed under the GNU GPL, and many
other libraries (GTK, libadwaita, cairo, pango, ... under the LGPL; others
under MIT, BSD, Apache-2.0, MPL-2.0 and similar licenses). As a whole the
bundle is distributed under the terms of the GNU General Public License,
version 3 (COPYING).

Every library, its license and where its source is:
  share\\licenses\\PACKAGES.txt     the MSYS2 packages
  share\\licenses\\RUST-CRATES.txt  the Rust crates in inkpdf.exe
  share\\licenses\\spdx\\           the license texts

Where to get the source code: SOURCE.txt
"""
    )
    (dist / "SOURCE.txt").write_text(
        f"""Source code
===========

inkpdf: {REPO}/tree/v{version}
(or the source archive attached to the release on {REPO}/releases)

The libraries: every release on {REPO}/releases has the exact
MSYS2 source packages of the libraries in this bundle attached
(inkpdf-{version}-windows-sources.tar). Each is also listed, with its URL
at MSYS2, in share\\licenses\\PACKAGES.txt.

The Rust crates: their sources are at https://crates.io/, at the
versions listed in share\\licenses\\RUST-CRATES.txt (and in inkpdf's
Cargo.lock).
"""
    )
    print(f"notices: {len(used)} MSYS2 packages, {len(parts)} Rust crates, {len(ids)} licenses")
    if missing:
        print("notices: no SPDX text for: " + ", ".join(missing))


if __name__ == "__main__":
    main()
