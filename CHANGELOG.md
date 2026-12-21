# Changelog

All notable changes to inkpdf. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed
- Split view is a tab of its own: both documents share one tab, each half has a bar with its
  name, the halves can be swapped and scroll together (Match scroll), and closing the tab closes
  both.
- Night mode moved into the ⋯ menu; the page and zoom bar folds away with its > button.
- Bolder sidebar icons, with the active one filled in like the active tool.
- Tabs that aren't selected are drawn as boxes of their own.
- Zoom, page count and stroke widths use the UI's font and size.
- New installs start with the sidebar closed and pages not growing while writing.

## [0.1.0] - 2026-12-20

The first release, for Linux and Windows.

### Write and draw
- Pen with optional pressure and smoothed vector strokes; highlighter, freehand or snapped to
  the PDF's text.
- Shapes (rectangle, ellipse, line) with fill and a snap grid.
- Text boxes, Markdown boxes with inline math, and LaTeX boxes.
- Images on a page, with cropping.
- Eraser, lasso selection, restyling many objects at once, bringing to front and sending to
  back, and undo/redo for everything.

### Organize
- Page thumbnails: move, duplicate, rotate and delete pages; insert a PDF or blank pages.
- Pages grow into the margin when you write past their edge.
- Tabs, a file browser with recent files, and split view.
- `.inkpdf` files that embed the PDF; export to a flattened PDF.

### Read and present
- Search and copy text, and the PDF's table of contents.
- Light and dark themes, and night mode (dark pages, light ink).
- Presentation mode with a laser pointer.
- Touch: finger scrolling and pinch zoom.

### Safe
- PDFs are parsed in a sandboxed process (Landlock and seccomp on Linux; a job object and low
  integrity on Windows).
- Unsaved work is recovered after a crash.

### Get it
- Windows installer and portable zip.
- PKGBUILDs for the AUR packages `inkpdf` and `inkpdf-git`, in `packaging/arch`.
- Flatpak (build it yourself, or the bundle on the release page).

[Unreleased]: https://github.com/shiraayuki/inkpdf/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/shiraayuki/inkpdf/releases/tag/v0.1.0
