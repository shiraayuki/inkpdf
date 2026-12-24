# Changelog

All notable changes to inkpdf. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Formulas know much more LaTeX: matrices, `cases`, `aligned` and `array`, brackets that grow
  (`\left(`...`\right)`), limits above and below sums and `\lim`, accents (`\hat`, `\vec`, ...),
  `\text`, `\mathbb` and other alphabets, `\binom`, `\sqrt[3]{x}`, `\boxed`, function names and
  many more symbols.
- The search finds handwriting too, and what is written by hand can be turned into a formula (select
  it, right-click, "Convert to formula"). Both read on your device; the models they take (40 and
  120 MB) are downloaded from huggingface.co only when you ask for them, and can be removed in the
  settings. The one for text is made for German. The Flatpak may use the network now, for that
  download.
- Documents can be shared between devices with Syncthing, Nextcloud, Dropbox and the like: a file
  changed elsewhere while it is open here is noticed, and its changes are brought in - also into
  unsaved work, and on saving, which used to overwrite them. If both changed the same thing, both
  versions are kept. Copies such programs make of a file changed in two places are pointed out and
  can be merged (also with "Merge another copy…" in the menu).
- Saving a document with an embedded PDF leaves the PDF where it is in the file, so programs that
  sync only what changed in a file have little to send. Older versions of inkpdf read such files.

### Changed
- Long documents full of notes take far less memory: a step to undo keeps only the page it changed
  (was: a copy of every mark in the document), and drawing in them is quicker for it.
- Saving a document with a big PDF in it no longer takes the PDF's size in memory once more.
- Searching a long PDF shows how far it is, and no longer holds up the window while pages are being
  rendered.

### Fixed
- A high formula no longer runs into the line above it, `x_i^2` has both at the same place instead of
  one after the other, and the braces of a `{...}` group aren't shown.
- The last pages of very long documents (some thousand pages) are there when zoomed in; they stayed
  blank.
- Page numbers of three and more digits are no longer cut off in the bottom right corner.
- "Save as" and "Export as PDF" with a dot in the name ("Lecture 1.2") keep the whole name. The part
  after the dot was dropped, and with it another file ("Lecture 1") overwritten without asking.
- Autosave and Ctrl+S no longer end what is being typed; the letters typed on switched tools then.
- Switching tools, undoing or saving in the middle of dragging objects no longer loses or doubles
  them.
- Turning, moving, copying and deleting a page from the sidebar keep the text just being typed.
- Moved, resized and edited objects stay in front of and behind the same ones; they came to the
  front.
- Undoing leaves nothing selected that is no longer there.
- Text typed past the bottom of a page moves up instead of being cut off.
- Saving through a link writes the file it leads to instead of replacing the link, and a file only
  you may read stays that way.
- Starting inkpdf again, or opening a file with it, uses the window there is. A second window knew
  nothing of the first, so the same document open in both lost changes, and the first one's unsaved
  documents were offered (or discarded) as if it had crashed.
- After a crash, only documents with changes since the last save are offered for recovery.
- "Open" in a new tab opens the tab once a file is chosen, and none for a file that can't be read;
  the message about that names the file. A document that is open already is shown instead of opened
  twice.
- Undo, redo and zoom keys work after using a page's menu in the sidebar, too.
- Searching while presenting turns to the page of the hit instead of stopping between two pages.
- A document with a low, wide first page opens on page 1.
- Closing a document whose file was put in the trash asks first. "Save as" and "Export as PDF" start
  in the document's folder.
- A broken or malicious .inkpdf file can no longer hang inkpdf with ruling lines no distance apart,
  and pictures that claim to be enormous aren't decoded.
- On Linux, the separate program part that reads PDFs can no longer read your files or reach the
  network, so that a malicious PDF which takes it over finds nothing to steal. If the system can't
  shut it off, inkpdf says so.
- A PDF that hangs or crashes that part no longer hangs or closes inkpdf, and a document made of
  very many PDFs no longer starts a process for each.
- Letters a font doesn't have (Greek, Chinese, arrows, emoji and others) show in text boxes,
  Markdown and formulas, in a font that has them, instead of an empty box. Scripts written from
  right to left, or whose letters join, still aren't set properly.

## [0.3.0] - 2026-12-22

### Added
- Selected objects can be cut, copied, pasted and duplicated (Ctrl+X, C, V and D, a right-click, or
  in the Select tool's options), onto other pages and into other documents too. Text among them can
  be pasted into other apps.
- The page number in the bottom right corner can be typed over to go to a page (Ctrl+G).
- "Fit width" beside the zoom (Ctrl+2) makes the page as wide as fits beside the tools, and keeps it
  so when the window's size changes.
- PDF text picked out with the Select tool's Text mode can be highlighted or underlined, or copied,
  from a small bar that shows up at it.
- The line style of selected pen strokes and shapes can be changed (solid, dashed, dotted, dash-dot).
- Shortcuts for a new tab (Ctrl+T), closing the tab (Ctrl+W) and the whole page (Ctrl+0).
- The arrow keys move selected objects, by a point at a time or with Shift by a cell of the snap grid.
- The question about unsaved changes on closing a tab or the window can save them ("Save", or
  "Save all"), and names the documents they are in.
- A message says so when nothing can be drawn, typed or put on a page because the layer is hidden or
  locked, with a button to show or unlock it.
- A message says when a PDF has been exported, with a button to open it.

### Changed
- A zoom of 100 % now is the whole page in view, whatever its format and the window's size (was: a
  fixed size, for which an A4 page could be too tall). Documents open at it.
- Adding a page scrolls to it.
- Snapping to the grid is off until turned on in Settings: it wasn't clear why objects jumped.
  Whoever has used inkpdf before keeps it as it is.

### Fixed
- The text tool types over shapes, strokes and pictures too, so that a box can be labelled; a click
  there did nothing.
- Highlighting PDF text that runs up or down, as on turned pages, covers the lines (was: a big blot).
- Text being typed is kept when a page is added.
- After closing a tab the next one shows the page it was scrolled to.

## [0.2.1] - 2026-12-22

### Added
- A shape's fill can have a color of its own (in the shape tool's menu and the selection's);
  without one it goes along with the outline's, as before.

### Changed
- A shape's fill is set with a slider, from none to fully covering, that catches a little at
  none, light and max (was: one of these three).

### Fixed
- Pictures are in exported PDFs again: where the system decodes pictures in a program of its own
  (as on current Arch Linux), an empty frame was exported instead.
- Small text of PDFs with Type 3 fonts (as printed from Chrome) keeps its thin strokes at 100 %
  zoom and below; an E could look like an F.
- Formulas in Markdown boxes may contain `\,` and the like, `*` and several `_`; the spaces `\,`,
  `\;` and `\quad` are shown as spaces.
- Prices such as "5$ to 10$" are no longer taken for a formula, nor is anything in Markdown code.
- Code blocks in Markdown boxes keep their lines and end without a stray box.
- A tap with the shape tool no longer leaves a dot behind.
- Several files given at once (`inkpdf a.pdf b.pdf`, or picked in a file manager) all open, each in
  a tab.
- Page Up, Page Down and the like scroll the pages from the start, without a click on them first.
- Presenting from a later page shows that page at once; it was shifted down, or out of sight,
  until the next one was turned to.
- Dragging the selection's Width slider is one step to undo, not one per width passed on the way.

## [0.2.0] - 2026-12-22

### Added
- Layers (a new sidebar section): document-wide layers to show, hide, lock, rename, reorder and
  delete; new marks go on the chosen one, the selection can be moved to another, and hidden
  layers are left out of exported PDFs.
- The shape tool draws arrows too.
- With the shape tool and a fill chosen, a tap inside a shape fills it. Of shapes inside one
  another the innermost is filled, and its fill goes under the writing and shapes on it.
- Line styles for the pen and shapes: solid, dashed, dotted or dash-dot (in the tools' menus),
  with pen pressure too; a shape held from a pen stroke takes the pen's.
- A partial eraser (in the eraser's menu, beside erasing whole strokes): it cuts away only
  what it goes over, and what is left of a broken line keeps its dashes where they were; a shape
  it cuts becomes a stroke along its outline.
- Each tab keeps its place: switching back, or reopening tabs on start, shows the page it was
  scrolled to.
- Hold to draw shapes: rest the pen (or highlighter) at the end of a stroke for half a second
  and it becomes a straight line at any angle, an arrow (shaft, then both barbs, in one go), a
  rectangle, an ellipse or circle, a triangle, or a tilted four-sided shape such as a diamond,
  shown before you lift the pen. The pen may wander a little while resting, and a shape once
  made stays until the pen is lifted. Strokes like none of them stay as drawn; Alt or the new
  setting under Shapes turns it off.

### Changed
- A press with the selection tool that picks an object only selects it; moving it takes a new
  press, so picking something no longer moves it by accident.
- The shape tool's shapes and the fills (in its menu and the selection's) are shown as icons
  instead of words.

### Fixed
- Markdown and LaTeX boxes no longer take on the plain text's color, font or bold/italic while
  being typed, and the style shortcuts leave them alone.

## [0.1.1] - 2026-12-21

### Added
- Reopen tabs on start (Settings → Saving): the files and split views open when inkpdf closed
  come back, with their names, zoom and the active tab.
- The stylus's eraser end, or a barrel button held, switches to the Eraser while in use.
- Split views are named "Split View N" and can be renamed; Match zoom; the pen on a half's bar
  picks the half to work on.

### Fixed
- Undo and redo keep working after switching tabs.

### Changed
- Split view is a tab of its own: both documents share one tab, each half has a bar with its
  name, the halves can be swapped and scroll together (Match scroll), and closing the tab closes
  both.
- Night mode moved into the ⋯ menu; the page and zoom bar folds away with its > button.
- The sidebar's sections are in the top bar, over the sidebar; bolder icons.
- Tabs that aren't selected have the selected one's shape, in a color of their own.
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

[Unreleased]: https://github.com/shiraayuki/inkpdf/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/shiraayuki/inkpdf/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/shiraayuki/inkpdf/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/shiraayuki/inkpdf/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/shiraayuki/inkpdf/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/shiraayuki/inkpdf/releases/tag/v0.1.0
