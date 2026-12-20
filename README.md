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

## Features

- **Open PDFs or start blank** — view and annotate existing PDFs, or start from a blank page
  with a choice of plain, grid, dotted, or lined patterns.
- **Pen** with live stroke smoothing (via `ink-stroke-modeler`, the same smoothing Rnote uses),
  rendered as vector strokes, not raster ink.
- **Shapes** — rectangle, ellipse, and line, with adjustable color and stroke width.
- **Text** — multi-line text boxes with bold, italic, underline, strikethrough, custom color,
  and font selection.
- **Markdown** boxes — headings, bold/italic, lists, code, rules, and inline LaTeX math
  (`$...$` / `$$...$$`) rendered live.
- **Dedicated LaTeX boxes** — a box that's entirely math mode, no `$...$` needed; resize a
  formula that's gotten too small by right-click-dragging inside it.
- **Eraser** and a **lasso** tool for rectangular or freeform multi-selection, with bulk
  restyling (color, width) across a whole selection.
- **Undo/redo** across every tool.
- **Tabs** — multiple documents open at once.
- **Built-in file browser** — a slide-in sidebar to open files without a dialog.
- **Own file format** (`.inkpdf`) — gzip-compressed JSON that embeds the source PDF, so a saved
  file is fully self-contained.
- **PDF export** — flattens the background and every annotation into a real, standalone PDF.
- **Sandboxed PDF parsing** — all PDF parsing/rendering runs in a separate process, restricted
  via Landlock and seccomp on Linux, and via a job object and low integrity on Windows, so a
  malicious or malformed PDF can't do anything with the app's own privileges.
- Light/dark theme, persisted tool defaults, and zoom controls.

## Installation

inkpdf runs on Linux and Windows. There's no published release yet, but you can build a
proper sandboxed Flatpak (or build from source) yourself, and a Windows build on Linux.

### Flatpak

Requires `flatpak` and `flatpak-builder`, plus the Flathub remote:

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

### Build from source

#### Dependencies

- Rust (stable, edition 2024 support required — 1.85+)
- `gtk4`, `libadwaita`, `poppler-glib` (development packages)

On Arch Linux:

```sh
sudo pacman -S gtk4 libadwaita poppler-glib
```

#### Build

```sh
git clone https://github.com/shiraayuki/inkpdf
cd inkpdf
cargo build --release
./target/release/inkpdf
```

### Windows

The Windows build is made on Linux, in a container (podman): llvm-mingw and MSYS2's clang64
packages of GTK 4, libadwaita and poppler, with Rust's `x86_64-pc-windows-gnullvm` target.

```sh
packaging/windows/build.sh
```

This gives `target/windows/inkpdf-windows-x86_64.zip`: a folder to unpack anywhere and start
`bin\inkpdf.exe` from, nothing to install. `build.sh --smoke` also starts it once under Wine
and saves a screenshot (`target/windows/smoke.png`). The bundle's `README.txt` says how to get
timings (to compare with Linux) and check the sandbox there.

## Screenshots

| | |
|---|---|
| ![Highlighting a figure caption](docs/screenshots/annotating.png) | ![Typing a LaTeX box](docs/screenshots/latex-box.png) |
| Pen, highlighter and shapes | LaTeX and Markdown boxes |
| ![Dark theme with the file browser](docs/screenshots/dark-mode.png) | ![A problem sheet opened beside the lecture](docs/screenshots/split-view.png) |
| Dark theme and the file browser | Split view |
| ![Night mode: dark pages, light ink](docs/screenshots/night-mode.png) | ![Presenting a page](docs/screenshots/presentation.png) |
| Night mode | Presentation mode |
