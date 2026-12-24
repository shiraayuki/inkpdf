# inkpdf

A PDF viewer and annotator for Linux and Windows. Open a PDF (or start from a blank page) and draw, type,
or sketch on top with a pen, shapes, text, Markdown, or LaTeX math boxes — annotations live in
their own layer over the rendered PDF, and export back into a real, flattened PDF file.

Built with Rust, GTK4, and libadwaita. Inspired by [Rnote](https://github.com/flxzt/rnote)'s
simplicity, with room to grow toward Xournal++-style depth.

![inkpdf with an annotated lecture](docs/screenshots/main-window.png)

What an annotated document exported from inkpdf looks like:
[docs/showcase/showcase.pdf](docs/showcase/showcase.pdf) (made from
[showcase.inkpdf](docs/showcase/showcase.inkpdf), which opens in inkpdf).

Website, with an install guide and FAQ: <https://shiraayuki.github.io/inkpdf/>

## Features

**Write and draw**

- **Pen** with pressure (optional) and live stroke smoothing (via `ink-stroke-modeler`, the
  same smoothing Rnote uses), rendered as vector strokes, not raster ink.
- **Highlighter** — freehand, or snapped to the PDF's own text lines; text picked out with the
  Select tool can be highlighted or underlined too.
- **Shapes** — rectangle, ellipse, and line, with color, stroke width, an optional fill, and an
  optional snap grid.
- **Text** boxes with bold, italic, underline, strikethrough, color, and font; **Markdown**
  boxes with headings, lists, code, and inline LaTeX math (`$...$` / `$$...$$`) rendered live;
  and **LaTeX boxes** that are all math, from fractions to matrices and `cases` — resize a formula
  by right-click-dragging inside it.
- **Images** placed on a page and cropped.
- **Eraser**, and a **lasso** for rectangular or freeform selections: restyle many objects at
  once, bring them to the front or send them to the back, or copy them to another page or
  document.
- **Undo/redo** across every tool.

**Organize**

- **Page thumbnails** — move, duplicate, rotate, or delete pages; insert another PDF or blank
  pages (plain, grid, dotted, or lined).
- **Room in the margins** — write past a page's edge, and the page grows to fit.
- **Tabs**, a slide-in **file browser** with recent files, and a **split view** to read one
  document beside another.
- **Own file format** (`.inkpdf`) — gzip-compressed JSON that embeds the source PDF, so a saved
  file is fully self-contained, and the original PDF is never written to.
- **Made to be synced** — a file changed on another device is merged with what you have open,
  not overwritten; conflicting copies left by Syncthing, Nextcloud or Dropbox can be merged too.
- **PDF export** — flattens the pages and every annotation into a real, standalone PDF.

**Read and present**

- **Handwriting** — search in it, or turn it into a formula. It is read on your device, with
  models downloaded only if you ask for them.
- **Search** and copy text, and the PDF's **table of contents** in the sidebar.
- **Light and dark** themes, and a **night mode**: dark pages with light ink, for reading
  (exports stay as they are).
- **Presentation mode** — full-screen pages with a laser pointer.
- **Touch** — scroll with a finger while the pen writes; pinch to zoom.

**Safe**

- **Sandboxed PDF parsing** — all PDF parsing/rendering runs in a separate process, restricted
  via Landlock and seccomp on Linux, and via a job object and low integrity on Windows, so a
  malicious or malformed PDF can't do anything with the app's own privileges.
- **Crash recovery** — unsaved work is saved in the background and offered back after a crash.
- **No accounts, no telemetry.** The network is only used if you choose to download a handwriting
  model.

## Install

### Windows

Download from the [latest release](https://github.com/shiraayuki/inkpdf/releases/latest):

- `inkpdf-setup-x86_64.exe` — the installer (recommended). It installs for your user, without
  administrator rights, adds inkpdf to the Start menu and to "Open with" for PDFs, and opens
  `.inkpdf` files. Uninstall it under Settings → Apps.
- `inkpdf-windows-x86_64.zip` — the portable version: unpack it anywhere and start
  `bin\inkpdf.exe`.

inkpdf isn't signed yet, so Windows SmartScreen may warn the first time ("Windows protected
your PC"): click **More info**, then **Run anyway**. To be sure the download is the one
released, compare its SHA-256 (`certutil -hashfile inkpdf-setup-x86_64.exe SHA256`) with
`SHA256SUMS.txt` on the release page.

Windows 10 or 11, 64-bit (x64; Windows 11 on ARM runs it emulated).

### Arch Linux

From the AUR (once the packages are up): [`inkpdf`](https://aur.archlinux.org/packages/inkpdf)
for releases, or [`inkpdf-git`](https://aur.archlinux.org/packages/inkpdf-git) for the latest
code.

```sh
yay -S inkpdf
```

### Flatpak

inkpdf isn't on Flathub yet. You can build and install the Flatpak yourself: it needs `flatpak`
and `flatpak-builder`, plus the Flathub remote:

```sh
flatpak remote-add --if-not-exists --user flathub https://flathub.org/repo/flathub.flatpakrepo
```

Then, from a checkout of this repo:

```sh
flatpak install --user flathub org.gnome.Platform//51 org.gnome.Sdk//51 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08
flatpak-builder --user --install --force-clean build-dir io.github.shiraayuki.inkpdf.json
flatpak run io.github.shiraayuki.inkpdf
```

This builds poppler from source and inkpdf offline against the vendored crates in
`cargo-sources.json`, so the first build takes a few minutes. All PDF parsing/rendering happens
in a Landlock+seccomp-sandboxed subprocess regardless of how you install inkpdf (see
"Sandboxed PDF parsing" above) — the Flatpak's own sandbox is on top of that, not instead of it.

Release pages also have a Flatpak bundle (`inkpdf-<version>-x86_64.flatpak`):
`flatpak install --user inkpdf-<version>-x86_64.flatpak` (with the Flathub remote added, for
the GNOME runtime).

## Build from source

### Dependencies

- Rust (stable, edition 2024 support required — 1.85+)
- `gtk4`, `libadwaita`, `poppler-glib` (development packages)

On Arch Linux:

```sh
sudo pacman -S gtk4 libadwaita poppler-glib
```

### Build

```sh
git clone https://github.com/shiraayuki/inkpdf
cd inkpdf
cargo build --release
./target/release/inkpdf
```

### For Windows

The Windows build is made on Linux, in a container (podman): llvm-mingw and MSYS2's clang64
packages of GTK 4, libadwaita and poppler, with Rust's `x86_64-pc-windows-gnullvm` target.

```sh
packaging/windows/build.sh
```

This gives `target/windows/inkpdf-windows-x86_64.zip` (the portable folder) and
`target/windows/inkpdf-setup-x86_64.exe` (the installer, made with Inno Setup under Wine).
`build.sh --smoke` also starts the bundle once under Wine and saves a screenshot
(`target/windows/smoke.png`). The bundle's `README.txt` says how to get timings (to compare with
Linux) and check the sandbox there. `packaging/windows/fetch-sources.sh` gathers the source
packages of the bundled libraries, to publish next to a release.

### Packaging

- `packaging/arch/` — the AUR packages.
- `packaging/winget/` — the winget manifest, and how to submit it.
- `.github/workflows/` — CI; a `v*` tag builds everything into a draft release.

Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## Screenshots

| | |
|---|---|
| ![Highlighting a figure caption](docs/screenshots/annotating.png) | ![Typing a LaTeX box](docs/screenshots/latex-box.png) |
| Pen, highlighter and shapes | LaTeX and Markdown boxes |
| ![Dark theme with the file browser](docs/screenshots/dark-mode.png) | ![A problem sheet opened beside the lecture](docs/screenshots/split-view.png) |
| Dark theme and the file browser | Split view |
| ![Night mode: dark pages, light ink](docs/screenshots/night-mode.png) | ![Presenting a page](docs/screenshots/presentation.png) |
| Night mode | Presentation mode |

## License

inkpdf's own code is licensed under the [MIT license](LICENSE).

inkpdf reads and renders PDFs with [poppler](https://poppler.freedesktop.org/), which is
licensed under the GNU GPL; so a built inkpdf, which includes or links poppler, is distributed
under the terms of the GPL. The Windows downloads include poppler, GTK, libadwaita and other
libraries: their licenses and where to get their sources are listed in the download
(`NOTICE.txt`, `SOURCE.txt`, `share\licenses\`).
