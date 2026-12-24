use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk::cairo;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use ink_stroke_modeler_rs::{ModelerInput, ModelerInputEventType, ModelerParams, StrokeModeler};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd, TextMergeStream};
use uuid::Uuid;

use crate::engine::OpenDocument;
use crate::engine::document::{
    A4, Annotation, AnnotationKind, Color, DEFAULT_PATTERN_SPACING, Document, ImageAnnotation, Layer, Margins,
    layer_editable, layer_rank, painted,
    FillChange, LatexAnnotation, MarkdownAnnotation, Page, PageKind, SharedPage, PagePattern, PdfSource, ShapeAnnotation, ShapeFill,
    LineStyle, ShapeKind, StrokeAnnotation, TextAnnotation, TextRun, TextStyle,
};
use crate::engine::storage;
use crate::engine::pdf::{CharBox, OutlineEntry, PageText, PdfDocument, RenderTicket, Urgency};
use crate::engine::handwriting::{self, Ink, TextReader};
use crate::engine::merge::{Merged, merge};
use crate::ui::fonts;
use crate::ui::math::{Formula, formula_lines};
use crate::ui::page_area::PageArea;
use crate::ui::shortcuts::{Command, Keymap};

const PAGE_GAP: f64 = 16.0;
/// How many pages either side of those in view keep their renders.
const KEEP_RENDERED: usize = 2;
const MIN_ZOOM: f64 = 0.1;
const MAX_ZOOM: f64 = 6.0;
const ZOOM_STEP: f64 = 1.25;
/// How fast Ctrl+scrolling on a touchpad zooms: the zoom changes by a
/// factor e for this many over-1 pixels of scrolling.
const TOUCHPAD_ZOOM_RATE: f64 = 0.01;
/// How long Ctrl+scrolling on a touchpad must rest before the zoom it got
/// to is laid out.
const ZOOM_SETTLE: Duration = Duration::from_millis(160);
const TEXT_SIZE: f64 = 16.0;
const MIN_BOX_WIDTH: f64 = 4.0;
/// The narrowest a Markdown or LaTeX source wraps while typed, in points,
/// however near the page's edge its box starts.
const MIN_WRAP: f64 = 120.0;
/// The room kept between a wrapping source and the page's edge, in points.
const EDIT_EDGE_GAP: f64 = 8.0;
/// Squared pixel distance a press must move before it counts as a drag (not a click).
const DRAG_THRESHOLD_SQ: f64 = 9.0;
const LATEX_MIN_SIZE: f64 = 4.0;
const LATEX_MAX_SIZE: f64 = 300.0;
/// Smallest side an image can be resized down to (page points).
const IMAGE_MIN_SIDE: f64 = 8.0;
/// Largest fraction of the page a freshly inserted image may cover.
const IMAGE_INSERT_MAX_FRACTION: f64 = 0.6;
// Canvas backdrop behind the pages, per theme (r, g, b).
// These match the "desk" tones of the window palette in ui/style.rs
// (#101114 dark, #E4E6EA light).
const CANVAS_BG_DARK: (f64, f64, f64) = (0.063, 0.067, 0.078);
const CANVAS_BG_LIGHT: (f64, f64, f64) = (0.894, 0.902, 0.918);
// Bounding-box colors (r, g, b, a); the active/selection tones are the app's
// single vermilion accent from ui/style.rs (#CF3D22).
const BOX_ACTIVE: (f64, f64, f64, f64) = (0.812, 0.239, 0.133, 1.0);
const BOX_ANNOTATION: (f64, f64, f64, f64) = (0.55, 0.55, 0.60, 0.9);
const SELECTION_FILL: (f64, f64, f64, f64) = (0.812, 0.239, 0.133, 0.24);
/// How far (in screen pixels) around a selection frame's corner a press still
/// grabs that corner's resize handle.
const HANDLE_REACH: f64 = 9.0;
/// Half the side of a drawn resize handle, in screen pixels.
const HANDLE_HALF: f64 = 4.0;
/// Screen pixels around the selection frame that still count as "on the
/// selection" for starting a move - without it a perfectly straight line
/// (a frame with no height) could not be grabbed at all.
const SELECTION_SLACK: f64 = 5.0;
/// Smallest factor a selection can be scaled down by in one gesture.
const MIN_SCALE: f64 = 0.05;
const TEXT_MIN_SIZE: f64 = 4.0;
const TEXT_MAX_SIZE: f64 = 400.0;
/// A pen stroke at least this long (page points) that strays no further
/// from a horizontal or vertical line than `straight_tolerance` allows is
/// straightened when it is finished.
const STRAIGHT_MIN_LENGTH: f64 = 24.0;
/// How far an arrow's barbs open from its shaft (radians).
const ARROW_ANGLE: f64 = 0.5;
/// How long the pen rests at a stroke's end before the stroke becomes a
/// shape, and how far (widget pixels) it may drift meanwhile: a hand
/// holding a pen "still" wanders a little.
/// How far (widget px) a press may move and still be a tap.
const TAP_SLOP: f64 = 4.0;
const HOLD_DELAY: Duration = Duration::from_millis(500);
const HOLD_RADIUS: f64 = 12.0;
/// How often a stroke being drawn is checked for a resting pen.
const HOLD_TICK: Duration = Duration::from_millis(50);

/// How long change notifications are held back so a burst of redraws (a pen
/// stroke in progress, scrolling) reaches the listeners as one call.
const NOTIFY_DELAY: Duration = Duration::from_millis(80);
/// Presenting: how far scrolling on a touchpad goes to turn a page, and
/// how long after a turn the rest of the flick is let pass.
const PAGE_TURN_SCROLL: f64 = 40.0;
const PAGE_TURN_QUIET: Duration = Duration::from_millis(300);

/// A single character with its own style (color, font, highlight, weight).
#[derive(Clone)]
struct Glyph {
    ch: char,
    /// Shared by the glyphs of a run (copied only when one is restyled):
    /// a style holds its font's name, too much to copy per character.
    style: Rc<TextStyle>,
}

/// Whether an edit session's raw glyph buffer will commit as a styled text
/// box or as Markdown source (rendered/parsed fresh on commit).
#[derive(Clone, Copy, PartialEq)]
enum TextEditKind {
    Text,
    Markdown,
    Latex,
}

/// A text or Markdown box currently being typed (the raw source, in both
/// cases - Markdown is only parsed/rendered once committed). `x`/`y` are the
/// top-left anchor in page points.
struct TextEdit {
    page: usize,
    x: f64,
    y: f64,
    size: f64,
    glyphs: Vec<Glyph>,
    /// Caret position as a glyph (character) index.
    cursor: usize,
    /// Selection anchor (glyph index); the selection spans anchor..cursor.
    anchor: Option<usize>,
    id: Uuid,
    /// Where among the page's annotations the box was, if it isn't new.
    index: Option<usize>,
    /// The layer the box goes on (or stays on).
    layer: Uuid,
    kind: TextEditKind,
    /// Where typed lines wrap, in points from the box's left edge: Markdown
    /// and LaTeX sources wrap at the page's right edge while being typed (the
    /// box shows the rendered result once done); plain text doesn't wrap.
    wrap: f64,
}

impl TextEdit {
    /// The wrap width for a box of `kind` at `x` on a page `page_width`
    /// wide: up to the page's edge, but never narrower than `MIN_WRAP`.
    fn wrap_for(kind: TextEditKind, x: f64, page_width: Option<f64>) -> f64 {
        match (kind, page_width) {
            (TextEditKind::Markdown | TextEditKind::Latex, Some(width)) => (width - x - EDIT_EDGE_GAP).max(MIN_WRAP),
            _ => f64::INFINITY,
        }
    }

    /// Puts the box on `page` as it is now: back where it was, or on top if
    /// it is new. One with nothing in it isn't kept.
    fn put_on(&self, page: &mut Page) {
        if self.is_blank() {
            return;
        }
        let (x, y, size) = (self.x, self.y, self.size);
        let kind = match self.kind {
            TextEditKind::Text => AnnotationKind::Text(TextAnnotation { x, y, size, runs: self.to_runs() }),
            TextEditKind::Markdown => {
                AnnotationKind::Markdown(MarkdownAnnotation { x, y, size, source: self.plain_text() })
            }
            TextEditKind::Latex => AnnotationKind::Latex(LatexAnnotation { x, y, size, source: self.plain_text() }),
        };
        // A box that came out wider than the room to the page's right edge
        // (a rendered formula, say) moves left to fit, one that goes on
        // past the bottom edge moves up.
        let (bx, by, bw, bh) = annotation_bounds(&kind);
        let over = (bx + bw + EDIT_EDGE_GAP - page.width).min(bx).max(0.0);
        let below = (by + bh - page.height).min(by).max(0.0);
        let kind = if over > 0.0 || below > 0.0 { translate_annotation(&kind, -over, -below) } else { kind };
        let index = self.index.unwrap_or(usize::MAX);
        put_back(&mut page.annotations, [(index, Annotation { id: self.id, layer: self.layer, kind })]);
    }

    /// The box's lines laid out, wrapped where the edit wraps.
    fn laid_out(&self, c: &cairo::Context) -> TextLayout {
        layout(c, self.size, &self.glyphs, self.wrap)
    }

    /// The box's (width, height) in points.
    fn extent(&self) -> (f64, f64) {
        with_scratch(
            |c| {
                let l = self.laid_out(c);
                (l.max_width.max(MIN_BOX_WIDTH), l.line_height * l.line_count as f64)
            },
            (MIN_BOX_WIDTH, self.size),
        )
    }

    /// The glyph index nearest to (dx, dy), relative to the box's top left.
    fn cursor_at(&self, dx: f64, dy: f64) -> usize {
        with_scratch(|c| cursor_in_layout(&self.laid_out(c), dx, dy), 0)
    }

    /// The selected glyph range, if any (non-empty).
    fn selection(&self) -> Option<(usize, usize)> {
        self.anchor
            .map(|a| (a.min(self.cursor), a.max(self.cursor)))
            .filter(|(s, e)| s != e)
    }

    fn delete_selection(&mut self) -> bool {
        if let Some((s, e)) = self.selection() {
            self.glyphs.drain(s..e);
            self.cursor = s;
            self.anchor = None;
            true
        } else {
            false
        }
    }

    fn insert(&mut self, ch: char, style: TextStyle) {
        self.delete_selection();
        // Shares the style of the glyph before, if it is the same.
        let style = match self.cursor.checked_sub(1).and_then(|i| self.glyphs.get(i)) {
            Some(before) if *before.style == style => before.style.clone(),
            _ => Rc::new(style),
        };
        self.glyphs.insert(self.cursor, Glyph { ch, style });
        self.cursor += 1;
        self.anchor = None;
    }

    fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor > 0 {
            self.glyphs.remove(self.cursor - 1);
            self.cursor -= 1;
        }
    }

    fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor < self.glyphs.len() {
            self.glyphs.remove(self.cursor);
        }
    }

    fn set_cursor(&mut self, pos: usize, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = pos.min(self.glyphs.len());
    }

    fn line_start(&self, pos: usize) -> usize {
        let mut i = pos;
        while i > 0 && self.glyphs[i - 1].ch != '\n' {
            i -= 1;
        }
        i
    }

    fn line_end(&self, pos: usize) -> usize {
        let mut i = pos;
        while i < self.glyphs.len() && self.glyphs[i].ch != '\n' {
            i += 1;
        }
        i
    }

    fn move_left(&mut self, extend: bool) {
        let p = self.cursor.saturating_sub(1);
        self.set_cursor(p, extend);
    }

    fn move_right(&mut self, extend: bool) {
        let p = (self.cursor + 1).min(self.glyphs.len());
        self.set_cursor(p, extend);
    }

    /// Word boundary to the left of `pos`: skip whitespace, then the word itself.
    fn word_left(&self, pos: usize) -> usize {
        let mut i = pos;
        while i > 0 && self.glyphs[i - 1].ch.is_whitespace() {
            i -= 1;
        }
        while i > 0 && !self.glyphs[i - 1].ch.is_whitespace() {
            i -= 1;
        }
        i
    }

    /// Word boundary to the right of `pos`: skip whitespace, then the word itself.
    fn word_right(&self, pos: usize) -> usize {
        let mut i = pos;
        while i < self.glyphs.len() && self.glyphs[i].ch.is_whitespace() {
            i += 1;
        }
        while i < self.glyphs.len() && !self.glyphs[i].ch.is_whitespace() {
            i += 1;
        }
        i
    }

    fn move_word_left(&mut self, extend: bool) {
        let p = self.word_left(self.cursor);
        self.set_cursor(p, extend);
    }

    fn move_word_right(&mut self, extend: bool) {
        let p = self.word_right(self.cursor);
        self.set_cursor(p, extend);
    }

    fn move_home(&mut self, extend: bool) {
        let p = self.line_start(self.cursor);
        self.set_cursor(p, extend);
    }

    fn move_end(&mut self, extend: bool) {
        let p = self.line_end(self.cursor);
        self.set_cursor(p, extend);
    }

    fn move_up(&mut self, extend: bool) {
        self.move_line(-1, extend);
    }

    fn move_down(&mut self, extend: bool) {
        self.move_line(1, extend);
    }

    /// Moves the caret one line up/down, keeping the same character column.
    fn move_line(&mut self, dir: isize, extend: bool) {
        let start = self.line_start(self.cursor);
        let col = self.cursor - start;
        if dir < 0 {
            if start == 0 {
                return;
            }
            let prev_start = self.line_start(start - 1);
            let prev_end = start - 1; // the '\n' ending the previous line
            self.set_cursor((prev_start + col).min(prev_end), extend);
        } else {
            let end = self.line_end(self.cursor);
            if end >= self.glyphs.len() {
                return;
            }
            let next_start = end + 1;
            let next_end = self.line_end(next_start);
            self.set_cursor((next_start + col).min(next_end), extend);
        }
    }

    fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.glyphs.len();
    }

    /// Applies `f` to every selected glyph's style; returns whether a selection existed.
    fn style_selection(&mut self, f: impl Fn(&mut TextStyle)) -> bool {
        if let Some((s, e)) = self.selection() {
            for g in &mut self.glyphs[s..e] {
                f(Rc::make_mut(&mut g.style));
            }
            true
        } else {
            false
        }
    }

    /// Merges consecutive same-style glyphs into runs for storage.
    fn to_runs(&self) -> Vec<TextRun> {
        let mut runs: Vec<TextRun> = Vec::new();
        for g in &self.glyphs {
            match runs.last_mut() {
                Some(last) if last.style == *g.style => last.text.push(g.ch),
                _ => runs.push(TextRun { text: g.ch.to_string(), style: (*g.style).clone() }),
            }
        }
        runs
    }

    fn is_blank(&self) -> bool {
        self.glyphs.iter().all(|g| g.ch.is_whitespace())
    }

    /// The raw characters, ignoring per-glyph style - used for Markdown
    /// source, which carries no manual per-character styling.
    fn plain_text(&self) -> String {
        self.glyphs.iter().map(|g| g.ch).collect()
    }
}

/// Builds a plain (uniformly default-styled) glyph buffer from raw text, for
/// editing a Markdown box's source (which has no per-character styling).
fn glyphs_from_plain(source: &str) -> Vec<Glyph> {
    let style = Rc::new(TextStyle::default());
    source.chars().map(|ch| Glyph { ch, style: style.clone() }).collect()
}

/// An annotation lifted out of the model while being dragged (any kind).
/// `orig` is the untranslated/unresized snapshot taken at drag start, so each
/// frame's state is `apply(orig, total offset)` - never accumulated.
struct DragState {
    page: usize,
    /// Where among the page's annotations it goes back to.
    index: usize,
    annotation: Annotation,
    orig: AnnotationKind,
    kind: DragKind,
}

/// Whether an in-progress `dragging` lift is a move (plain left-click drag),
/// or - a right-click drag started inside a Latex box - a resize that
/// rescales `size`, anchored at the box's own top-left corner (its `x, y`
/// fields never change). `start` is the page-point where the resize drag
/// began, so distance-from-anchor growth/shrink works no matter where inside
/// the box the drag started.
#[derive(Clone, Copy)]
enum DragKind {
    Move,
    Resize { start: (f64, f64), orig_dist: f64, orig_size: f64 },
}

const PEN_WIDTH: f64 = 3.0;
const SHAPE_WIDTH: f64 = 3.0;
const ERASER_WIDTH: f64 = 10.0;
const MARKER_WIDTH: f64 = 12.0;
/// Default highlighter color: translucent yellow, drawn over the page content.
const MARKER_COLOR: Color = Color { r: 1.0, g: 0.85, b: 0.2, a: 0.35 };
/// Smallest allowed page dimension in points.
const MIN_PAGE: f64 = 50.0;

/// Longest time gap (seconds) fed to the modeler per input event. Pausing
/// mid-stroke with the button held produces a real gap of seconds; a fed gap
/// above sampling_max_outputs_per_call / sampling_min_output_rate (~0.11 s)
/// makes update() fail with TooFarApart *without* advancing the engine's time
/// anchor, so every later event would fail too and freeze the stroke. Idle
/// time is compressed away instead - it carries no geometry anyway.
const MAX_INPUT_GAP: f64 = 0.05;

/// Live smoothing state for the pen: Google's ink-stroke-modeler (the same one
/// Rnote uses) turns raw input events into a dejittered, upsampled point stream.
struct PenModel {
    modeler: StrokeModeler,
    started: Instant,
    last_time: f64,
    last_pos: (f64, f64),
    last_pressure: f64,
    /// Accumulated idle time compressed out by `cap_time`.
    time_offset: f64,
    /// Predicted tail (points with pressure) so the preview keeps up with
    /// the cursor despite the spring-model lag; never committed to the
    /// document.
    prediction: Vec<((f64, f64), f64)>,
}

impl PenModel {
    fn new(pos: (f64, f64)) -> Self {
        // Upstream suggested params assume centimeters; speeds/distances are
        // rescaled to PDF points (1 cm ≈ 28.35 pt).
        let params = ModelerParams {
            wobble_smoother_speed_floor: 37.0,
            wobble_smoother_speed_ceiling: 41.0,
            sampling_end_of_stroke_stopping_distance: 0.03,
            ..ModelerParams::suggested()
        };
        Self {
            modeler: StrokeModeler::new(params).expect("static modeler params are valid"),
            started: Instant::now(),
            last_time: 0.0,
            last_pos: pos,
            last_pressure: 1.0,
            time_offset: 0.0,
            prediction: Vec::new(),
        }
    }

    /// Maps a raw elapsed time onto the compressed timeline the modeler sees:
    /// at most `MAX_INPUT_GAP` after the previously fed event.
    fn cap_time(&mut self, raw: f64) -> f64 {
        let t = raw - self.time_offset;
        let capped = t.min(self.last_time + MAX_INPUT_GAP);
        self.time_offset += t - capped;
        capped
    }

    /// Feeds one input event and returns the newly modeled points, each
    /// with its (smoothed) pressure.
    fn feed(
        &mut self,
        event_type: ModelerInputEventType,
        pos: (f64, f64),
        time: f64,
        pressure: f64,
    ) -> Vec<((f64, f64), f64)> {
        self.last_time = time;
        self.last_pos = pos;
        self.last_pressure = pressure;
        self.modeler
            .update(ModelerInput { event_type, pos, time, pressure })
            .map(|out| out.iter().map(|r| (r.pos, r.pressure)).collect())
            .unwrap_or_default()
    }

    fn refresh_prediction(&mut self) {
        self.prediction = self
            .modeler
            .predict()
            .map(|out| out.iter().map(|r| (r.pos, r.pressure)).collect())
            .unwrap_or_default();
    }
}

/// A pen stroke's resting at its end, which turns it into a shape.
struct Hold {
    /// Where (widget coordinates) and since when the pen has stayed.
    anchor: (f64, f64),
    since: Instant,
    /// How many of the stroke's points were drawn before the rest, and
    /// where (page-local) the pen came to rest: the shape is made of
    /// those, not of the wandering while resting, nor of the smoothed
    /// points, which trail the pen a little.
    drawn: usize,
    rest: (f64, f64),
    /// Whether this rest was already looked at for a shape.
    tried: bool,
    /// The shape the stroke has become, shown instead of it, and put on
    /// the page instead when the pen is lifted (moving on keeps it).
    shape: Option<ShapeAnnotation>,
}

impl Hold {
    fn new(anchor: (f64, f64), drawn: usize, rest: (f64, f64)) -> Self {
        Hold { anchor, since: Instant::now(), drawn, rest, tried: false, shape: None }
    }
}

/// An in-progress drawing/erasing gesture (page-local coordinates in points).
enum Draw {
    /// `marker`: drawn with the highlighter rather than the pen.
    /// `pressures`: the pen pressure at each point, kept only while
    /// pressure sensitivity is on (`pressured`) - else the stroke is even.
    Stroke {
        page: usize,
        points: Vec<(f64, f64)>,
        pressures: Vec<f64>,
        pressured: bool,
        color: Color,
        width: f64,
        model: Box<PenModel>,
        marker: bool,
        dash: LineStyle,
        hold: Hold,
    },
    /// `origin`: where the press actually was, before `start` moved onto
    /// the grid - what the direction of a line is judged from.
    Shape {
        page: usize,
        shape: ShapeKind,
        origin: (f64, f64),
        start: (f64, f64),
        end: (f64, f64),
        color: Color,
        width: f64,
        fill: ShapeFill,
        dash: LineStyle,
        /// Whether the pointer has gone further from `origin` than a tap.
        moved: bool,
    },
    /// Erasing: `baseline` is the page snapshot before this drag, recorded on commit
    /// if anything was actually removed.
    Erase { baseline: Vec<SharedPage>, changed: bool },
}

/// Max snapshots kept per direction (older ones are dropped).
const HISTORY_LIMIT: usize = 100;

/// Undo/redo history. Each entry is a snapshot of the page list (annotations +
/// page structure); the embedded PDF bytes are never copied, so history stays
/// cheap even for large documents.
#[derive(Default)]
struct History {
    undo: Vec<Vec<SharedPage>>,
    redo: Vec<Vec<SharedPage>>,
    slide: Slide,
}

/// Where a slider that restyles the selection is in its way: all it
/// changes from one press to the next is one step to undo.
#[derive(Clone, Copy, Default, PartialEq)]
enum Slide {
    #[default]
    None,
    /// Pressed, with nothing changed yet.
    Pressed,
    /// Its first change is recorded; the next ones belong to it.
    Recorded,
}

impl History {
    /// Records `snapshot` as a new undo point and invalidates the redo stack.
    fn record(&mut self, snapshot: Vec<SharedPage>) {
        self.slide = Slide::None;
        self.undo.push(snapshot);
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Records `snapshot` for a change made with a slider, unless this is
    /// a further one of the same slide.
    fn record_slide(&mut self, snapshot: Vec<SharedPage>) {
        match self.slide {
            Slide::Recorded => {}
            Slide::Pressed => {
                self.record(snapshot);
                self.slide = Slide::Recorded;
            }
            Slide::None => self.record(snapshot),
        }
    }

    /// Steps one entry: pops the target stack (redo if `forward`, else undo) and
    /// pushes `current` onto the opposite one. Returns the snapshot to apply, or
    /// `None` (leaving `current` untouched) when the target stack is empty.
    /// Whether there is an entry to step to (redo if `forward`, else undo).
    fn can_step(&self, forward: bool) -> bool {
        !if forward { &self.redo } else { &self.undo }.is_empty()
    }

    /// The pages a step (redo if `forward`, else undo) just left: the top
    /// of the opposite stack.
    fn peek_opposite(&self, forward: bool) -> Option<&Vec<SharedPage>> {
        if forward { &self.undo } else { &self.redo }.last()
    }

    fn step(&mut self, current: Vec<SharedPage>, forward: bool) -> Option<Vec<SharedPage>> {
        let (from, to) = if forward {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let prev = from.pop()?;
        self.slide = Slide::None;
        to.push(current);
        Some(prev)
    }
}

/// The transient bits drawn on top of the cached page surfaces.
struct Overlay<'a> {
    place_kind: Option<TextEditKind>,
    editing: Option<&'a TextEdit>,
    dragging: Option<&'a DragState>,
    selected: Option<(usize, Uuid)>,
    drawing: Option<&'a Draw>,
    lasso_selected: Option<&'a (usize, Vec<Uuid>)>,
    lasso_op: Option<&'a LassoOp>,
    layers: &'a [Layer],
}

/// A search through the document's PDF text: the hits found so far and
/// which one is current. A long document is looked through bit by bit
/// while the window is idle (see `Canvas::search_some`), from the page on
/// show on.
struct Search {
    query: String,
    /// The query as looked for (see `fold_query`).
    needle: Rc<str>,
    /// Every hit so far, in page order: its page and the boxes it covers,
    /// one per line it runs over.
    hits: Vec<(usize, Vec<Rect>)>,
    current: usize,
    /// The pages still to look through, the next one last.
    todo: Vec<usize>,
    /// The pages whose handwriting is still to look through, likewise.
    ink_todo: Vec<usize>,
    /// Whether to scroll to the first hit found.
    reveal: bool,
    /// Tells this search from the ones before it.
    id: u64,
}

impl Search {
    /// Adds the hits `found` on `page`; returns whether to scroll to the
    /// current one, which is the first there is then.
    fn add(&mut self, page: usize, found: Vec<Vec<Rect>>) -> bool {
        if found.is_empty() {
            return false;
        }
        // The pages are looked through from where the search began, so the
        // first page with hits holds the hit to start at.
        let at = self.hits.partition_point(|(p, _)| *p < page);
        let first = self.hits.is_empty();
        if !first && at <= self.current {
            self.current += found.len();
        }
        self.hits.splice(at..at, found.into_iter().map(|rects| (page, rects)));
        first && self.reveal
    }
}

/// Pen strokes picked to be read as a formula (see `Canvas::selected_ink`).
pub struct SelectedInk {
    /// The page's id.
    page: Uuid,
    ids: Vec<Uuid>,
    pub ink: Vec<Ink>,
}

/// The points of `annotation` if it was written with the pen; the
/// highlighter's strokes can be seen through.
fn is_ink(annotation: &Annotation) -> Option<&Ink> {
    match &annotation.kind {
        AnnotationKind::Stroke(stroke) if stroke.color.a > 0.9 => Some(&stroke.points),
        _ => None,
    }
}

/// What is written on `page`, where it can be seen.
fn handwriting_on(page: &Page, layers: &[Layer]) -> Vec<Ink> {
    page.annotations.iter().filter(|a| crate::engine::document::layer_visible(layers, a.layer)).filter_map(is_ink).cloned().collect()
}

/// Whether two lists hold the very same strokes (they are never changed in
/// place).
fn same_ink(a: &[Ink], b: &[Ink]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
}

/// How long a search looks through pages at a time, before letting the
/// window draw and handle input again.
const SEARCH_SLICE: Duration = Duration::from_millis(8);

/// How many characters of PDF text (with their boxes) are kept at most.
const TEXT_CACHE_CHARS: usize = 250_000;

/// The PDF pages' texts with their character boxes, read from the worker
/// as needed; past `TEXT_CACHE_CHARS` characters the least recently used
/// are let go.
#[derive(Default)]
struct TextCache {
    texts: HashMap<TextKey, (Rc<PageText>, u64)>,
    clock: u64,
    chars: usize,
}

impl TextCache {
    fn get(&mut self, key: &TextKey) -> Option<Rc<PageText>> {
        self.clock += 1;
        let clock = self.clock;
        self.texts.get_mut(key).map(|(text, used)| {
            *used = clock;
            text.clone()
        })
    }

    /// Like `get`, but without counting as a use.
    fn peek(&self, key: &TextKey) -> Option<&PageText> {
        self.texts.get(key).map(|(text, _)| &**text)
    }

    /// Keeps `text`, letting go of the least recently used others (never
    /// the one for `keep`) while there are too many characters.
    fn insert(&mut self, key: TextKey, text: Rc<PageText>, keep: Option<TextKey>) {
        self.clock += 1;
        self.chars += text.chars.len();
        if let Some((old, _)) = self.texts.insert(key, (text, self.clock)) {
            self.chars -= old.chars.len();
        }
        while self.chars > TEXT_CACHE_CHARS {
            let oldest = self
                .texts
                .iter()
                .filter(|(k, _)| **k != key && Some(**k) != keep)
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| *k);
            let Some((text, _)) = oldest.and_then(|k| self.texts.remove(&k)) else {
                break;
            };
            self.chars -= text.chars.len();
        }
    }

    fn clear(&mut self) {
        self.texts.clear();
        self.chars = 0;
    }
}

/// What a search looks through on a PDF page: its text folded (see
/// `fold_char`, every run of whitespace one space), with, for each byte,
/// the index of the page text's character it comes from. Kept for every
/// page looked through - a few bytes a character - so searching again
/// needs neither the worker nor the boxes until something is found.
struct SearchText {
    folded: String,
    origins: Vec<u32>,
}

impl SearchText {
    fn new(text: &PageText) -> Self {
        let mut folded = String::new();
        let mut origins = Vec::new();
        for (i, (ch, _)) in text.chars.iter().enumerate() {
            let ch = fold_char(*ch);
            if ch == ' ' && folded.ends_with(' ') {
                continue;
            }
            folded.push(ch);
            origins.resize(folded.len(), i as u32);
        }
        folded.shrink_to_fit();
        origins.shrink_to_fit();
        Self { folded, origins }
    }

    /// Where `needle` (see `fold_query`) occurs, not overlapping: the first
    /// and last character of each occurrence in the page text.
    fn find<'a>(&'a self, needle: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
        let any = if needle.is_empty() { 0 } else { usize::MAX };
        self.folded
            .match_indices(needle)
            .take(any)
            .map(|(at, hit)| (self.origins[at] as usize, self.origins[at + hit.len() - 1] as usize))
    }
}

/// A character as the search compares it: lower case, any whitespace a
/// space.
fn fold_char(ch: char) -> char {
    if ch.is_whitespace() { ' ' } else { ch.to_lowercase().next().unwrap_or(ch) }
}

/// `query` as the search looks for it: folded, its words one space apart.
fn fold_query(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ").chars().map(fold_char).collect()
}

/// The boxes of the hits of `needle` in `text`, one list per hit, found
/// with `searched` (made from `text`).
fn hits_in(searched: &SearchText, text: &PageText, needle: &str) -> Vec<Vec<Rect>> {
    searched.find(needle).filter_map(|(first, last)| Some(line_boxes(text.chars.get(first..=last)?))).collect()
}

/// An (x, y, width, height) box in page points.
type Rect = (f64, f64, f64, f64);

/// What a page's text boxes depend on: its PDF (source, page index), how
/// it is turned, and where its background sits (left and top margin, as
/// bits).
type TextKey = (usize, usize, usize, u64, u64);

fn text_key(page: &Page) -> Option<TextKey> {
    let PageKind::Pdf { page_index, source, turns } = page.kind else {
        return None;
    };
    Some((source, page_index, turns, page.margins.left.to_bits(), page.margins.top.to_bits()))
}

/// Gives `page` the margins `margins`, keeping its background's size.
fn set_margins(page: &mut Page, margins: Margins) {
    let (_, _, bw, bh) = page.background_rect();
    page.width = bw + margins.left + margins.right;
    page.height = bh + margins.top + margins.bottom;
    page.margins = margins;
}

/// The margins `page` needs to reach (`right`, `bottom`) in page points,
/// growing its right and bottom margins; `None` if it already does.
fn grown_margins(page: &Page, (right, bottom): (f64, f64)) -> Option<Margins> {
    let mut margins = page.margins;
    if right > page.width {
        margins.right += right - page.width;
    }
    if bottom > page.height {
        margins.bottom += bottom - page.height;
    }
    (margins != page.margins).then_some(margins)
}

/// The smallest margins `page` can have with all its annotations still on
/// it: the right and bottom ones shrink only as far as its content allows
/// (left and top stay).
fn least_margins(page: &Page) -> Margins {
    let (bx, by, bw, bh) = page.background_rect();
    let (mut right, mut bottom) = (bx + bw, by + bh);
    for annotation in &page.annotations {
        let (x, y, w, h) = annotation_bounds(&annotation.kind);
        // A line's bounds run along its middle; its ink reaches further.
        let ink = match &annotation.kind {
            AnnotationKind::Stroke(s) => s.width / 2.0,
            AnnotationKind::Shape(s) => s.width / 2.0,
            _ => 0.0,
        };
        right = right.max(x + w + ink);
        bottom = bottom.max(y + h + ink);
    }
    Margins { right: (right - bx - bw).min(page.margins.right).max(0.0), bottom: (bottom - by - bh).min(page.margins.bottom).max(0.0), ..page.margins }
}

/// An entry of the document's table of contents: how deep it is nested,
/// its title, the page of the document it leads to if any, and where on
/// that page (points from its top) if known.
#[derive(Clone, Debug, PartialEq)]
pub struct ContentsEntry {
    pub depth: usize,
    pub title: String,
    pub page: Option<usize>,
    pub top: Option<f64>,
}

/// A picture being cropped. It is taken off its page while this lasts
/// (drawn by the crop overlay instead) and put back when cropping ends.
struct CropOp {
    page: usize,
    /// Where it sat in the page's annotations.
    index: usize,
    annotation: Annotation,
    /// The whole picture's box on the page, uncropped.
    full: Rect,
    /// The box being kept.
    keep: Rect,
    /// A drag under way: what it moves (a handle 0-7 clockwise from the
    /// top left corner, or `CROP_MOVE` for the whole box) and the kept box
    /// when it began.
    drag: Option<(usize, Rect)>,
}

/// A drag on a page's edge: which page and edges, the margins when it
/// began, how far they may shrink (the page's content must still fit),
/// and the pages before it (for the undo step).
struct EdgeDrag {
    page: usize,
    right: bool,
    bottom: bool,
    start: Margins,
    least: (f64, f64),
    before: Vec<SharedPage>,
}

/// How far past a page's right or bottom edge a press grabs it (pixels).
const EDGE_GRAB: f64 = 10.0;
/// How far past a page's edge a stroke may run, to grow the page (points).
const GROW_REACH: f64 = 400.0;
/// Room left beyond a stroke that grew a page (points).
const GROW_PAD: f64 = 24.0;

/// `CropOp::drag` moving the whole kept box.
const CROP_MOVE: usize = 8;
/// The smallest kept box, in page points.
const CROP_MIN: f64 = 8.0;

/// Told (current hit, number of hits) when a search changes.
type SearchListener = Rc<dyn Fn(Option<(usize, usize)>)>;

/// A run of PDF text picked out on `page`, from character `anchor` (where
/// the drag began) to `head` (where it is now), indexes into the page's
/// `PageText`. `highlight`: made with the highlighter, so it becomes
/// highlighter strokes when the drag ends.
#[derive(Clone, Copy)]
struct PdfSelection {
    page: usize,
    anchor: usize,
    head: usize,
    highlight: bool,
}

impl PdfSelection {
    fn range(&self) -> std::ops::RangeInclusive<usize> {
        self.anchor.min(self.head)..=self.anchor.max(self.head)
    }
}

/// How picked-out PDF text can be marked.
#[derive(Clone, Copy, PartialEq)]
pub enum TextMark {
    Highlight,
    Underline,
}

/// The pages rendered for the screen. After a zoom change the old
/// renders are kept as stale ones, shown scaled until each page is
/// rendered again at the new zoom - so zooming never flashes blank pages.
/// Dropping a page (it changed) drops its stale render too.
#[derive(Default)]
struct PageCache {
    fresh: HashMap<usize, cairo::ImageSurface>,
    /// Renders from an earlier zoom, with that zoom.
    stale: HashMap<usize, (cairo::ImageSurface, f64)>,
    /// The pages' backgrounds (PDF page or paper, without annotations),
    /// with what they were rendered for: when only annotations change,
    /// a page is put together again from its background, without a trip
    /// to the PDF worker. Checked against the page rather than dropped
    /// with it, so they outlive every edit that leaves them as they are.
    backgrounds: HashMap<usize, (BackgroundKey, cairo::ImageSurface)>,
}

/// What a page's background depends on.
#[derive(Clone, PartialEq, Debug)]
struct BackgroundKey {
    kind: PageKind,
    margins: [u64; 4],
    pixels: (i32, i32),
}

impl BackgroundKey {
    fn of(page: &Page, pw: i32, ph: i32) -> Self {
        let m = page.margins;
        BackgroundKey {
            kind: page.kind.clone(),
            margins: [m.left.to_bits(), m.top.to_bits(), m.right.to_bits(), m.bottom.to_bits()],
            pixels: (pw, ph),
        }
    }
}

impl PageCache {
    fn get(&self, index: &usize) -> Option<&cairo::ImageSurface> {
        self.fresh.get(index)
    }

    fn insert(&mut self, index: usize, surface: cairo::ImageSurface) {
        self.stale.remove(&index);
        self.fresh.insert(index, surface);
    }

    fn remove(&mut self, index: &usize) {
        self.fresh.remove(index);
        self.stale.remove(index);
    }

    fn clear(&mut self) {
        self.fresh.clear();
        self.stale.clear();
    }

    /// Lets go of everything, backgrounds included.
    fn reset(&mut self) {
        *self = PageCache::default();
    }

    /// Page `index`'s background, if it was rendered for `key`.
    fn background(&self, index: usize, key: &BackgroundKey) -> Option<cairo::ImageSurface> {
        self.backgrounds.get(&index).filter(|(k, _)| k == key).map(|(_, s)| s.clone())
    }

    fn set_background(&mut self, index: usize, key: BackgroundKey, surface: cairo::ImageSurface) {
        self.backgrounds.insert(index, (key, surface));
    }

    /// Draws `annotation` onto page `index`'s render, if it has one of
    /// `pixels` size of its own (not shared with its background); returns
    /// whether it did. Then the page needn't be put together again.
    fn draw_onto(&mut self, index: usize, pixels: (i32, i32), zoom: f64, annotation: &AnnotationKind) -> bool {
        let Some(surface) = self.fresh.get(&index) else {
            return false;
        };
        let shared = self.backgrounds.get(&index).is_some_and(|(_, b)| b.to_raw_none() == surface.to_raw_none());
        if shared || (surface.width(), surface.height()) != pixels {
            return false;
        }
        let Ok(c) = cairo::Context::new(surface) else {
            return false;
        };
        c.scale(zoom, zoom);
        draw_annotation(&c, annotation);
        true
    }

    /// The zoom changed from `old`: every render becomes a stale one (and
    /// the backgrounds, now the wrong size, are let go).
    fn zoomed(&mut self, old: f64) {
        self.backgrounds.clear();
        for (index, surface) in self.fresh.drain() {
            self.stale.insert(index, (surface, old));
        }
    }

    fn stale(&self, index: &usize) -> Option<&(cairo::ImageSurface, f64)> {
        self.stale.get(index)
    }

    /// Lets go of the renders of pages before `first` and after `last`.
    fn keep_near(&mut self, first: usize, last: usize) {
        let near = |index: &usize| (first..=last).contains(index);
        let before = self.fresh.len() + self.stale.len();
        self.fresh.retain(|index, _| near(index));
        self.stale.retain(|index, _| near(index));
        self.backgrounds.retain(|index, _| near(index));
        if self.fresh.len() + self.stale.len() < before {
            release_freed_memory();
        }
    }
}

/// Hands memory freed by big buffers (page renders) back to the system;
/// glibc otherwise keeps much of it for reuse.
pub(crate) fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only walks the allocator's own free lists.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// A zoom gesture (pinch, or Ctrl+scroll on a touchpad) in progress.
/// Until it ends the layout stays at `base` and the screen is only scaled:
/// what was at `anchor` (drawing area coordinates) is drawn `scale` times
/// as big around where the fingers are now. Positions in the scrolled
/// view (`start`, `now`) are relative to its top-left corner.
///
/// Where the laid-out pages could not follow - a page narrower than the
/// view stays centered, the document's top and end don't scroll past the
/// view's edges - the scaled picture doesn't either, so nothing jumps
/// when the gesture ends.
#[derive(Clone, Copy, Debug)]
struct LiveZoom {
    base: f64,
    scale: f64,
    anchor: (f64, f64),
    start: (f64, f64),
    now: (f64, f64),
    /// The view's size and scroll position, the content's size and the
    /// drawing area's width, all when the gesture began.
    view: (f64, f64),
    scroll: (f64, f64),
    content: (f64, f64),
    area_w: f64,
}

impl LiveZoom {
    /// Where the drawing area's origin shows (drawing area coordinates):
    /// with the scale, the whole picture.
    fn offset(&self) -> (f64, f64) {
        let s = self.scale;
        let (ax, ay) = self.anchor;
        let (tx, ty) = (self.now.0 - self.start.0, self.now.1 - self.start.1);
        let (ox, oy) = (ax * (1.0 - s) + tx, ay * (1.0 - s) + ty);
        let ((vw, vh), (hx, hy), (cw, ch)) = (self.view, self.scroll, self.content);
        // Across: the area at the new zoom, its pages centered in it, and
        // the scroll position that layout allows.
        let new_w = ((cw - 2.0 * PAGE_GAP) * s + 2.0 * PAGE_GAP).max(vw);
        let centering = (new_w - s * self.area_w) / 2.0;
        let sx = (centering + hx - ox).clamp(0.0, (new_w - vw).max(0.0));
        let ox = centering - sx + hx;
        // Down: the document's top and end stay at the view's edges.
        let top = if ch * s <= vh { 0.0 } else { (oy - hy).clamp(vh - ch * s, 0.0) };
        (ox, top + hy)
    }

    /// Where the point at `p` (drawing area coordinates at `base`) shows.
    fn shows(&self, p: (f64, f64)) -> (f64, f64) {
        let (ox, oy) = self.offset();
        (p.0 * self.scale + ox, p.1 * self.scale + oy)
    }

    /// The point (drawing area coordinates at `base`) that shows at `q`.
    fn under(&self, q: (f64, f64)) -> (f64, f64) {
        let (ox, oy) = self.offset();
        ((q.0 - ox) / self.scale, (q.1 - oy) / self.scale)
    }
}

struct State {
    doc: Option<Document>,
    pdf: Option<PdfDocument>,
    /// The text of PDF pages read so far, by (source, page index, quarter
    /// turns), the boxes turned with the page; cleared with the document.
    page_texts: TextCache,
    /// What the search looks through, per PDF page (source, page index).
    search_texts: HashMap<(usize, usize), Rc<SearchText>>,
    /// How many searches were started (see `Search::id`).
    searches: u64,
    search: Option<Search>,
    /// The handwriting read so far, by page (`Page::id`), with the strokes
    /// it was read from; cleared with the document.
    ink_texts: HashMap<Uuid, (Vec<Ink>, Rc<Vec<handwriting::Line>>)>,
    /// Whether handwriting is being read for the search.
    reading_ink: bool,
    crop: Option<CropOp>,
    /// The tables of contents of the embedded PDFs read so far, by source.
    outlines: HashMap<usize, Rc<Vec<OutlineEntry>>>,
    /// PDF text picked out with the Select tool (or being highlighted), and
    /// whether a drag is extending it right now.
    pdf_selection: Option<PdfSelection>,
    pdf_selecting: bool,
    /// Told (current hit, number of hits) whenever the search changes.
    search_listener: Option<SearchListener>,
    zoom: f64,
    /// Rendered pages keyed by index.
    cache: PageCache,
    /// Which box-placement tool is active, if any (Text or Markdown); `None`
    /// for every other tool (Select, Pen, Shape, Eraser, Lasso).
    place_kind: Option<TextEditKind>,
    editing: Option<TextEdit>,
    /// Page nearest the viewport center; shown in the page indicator and anchors insert/delete.
    current: usize,
    /// Candidate for a box drag: (page, annotation index).
    drag_start: Option<(usize, usize)>,
    dragging: Option<DragState>,
    /// Widget-space start point while drag-selecting text inside the edited box.
    text_drag: Option<(f64, f64)>,
    /// Currently selected annotation (page, id) in move/select mode.
    selected: Option<(usize, Uuid)>,
    /// Font size for new text boxes (and the one being edited).
    text_size: f64,
    /// Style for newly typed characters (color, font, weight). Also applied to the
    /// current selection when a style control changes.
    text_style: TextStyle,
    /// Undo/redo snapshots.
    history: History,
    /// Page snapshot taken when the current edit session began, so the whole
    /// session (typing + styling) collapses into one undo entry on commit.
    edit_baseline: Option<Vec<SharedPage>>,
    /// The active tool (drives drawing, erasing, and the cursor).
    tool: Tool,
    /// In-progress pen stroke / shape / erase gesture.
    draw_op: Option<Draw>,
    /// Widget-space start point of the active draw gesture (offsets are relative to it).
    draw_origin: (f64, f64),
    pen_color: Color,
    pen_width: f64,
    /// Solid, dashed or dotted, for pen strokes and the shapes held from them.
    pen_dash: LineStyle,
    marker_color: Color,
    marker_width: f64,
    shape_kind: ShapeKind,
    shape_color: Color,
    shape_width: f64,
    shape_fill: ShapeFill,
    shape_dash: LineStyle,
    eraser_width: f64,
    /// Whether the eraser cuts away only what it touches, rather than
    /// taking whole strokes and shapes.
    eraser_partial: bool,
    /// Ruling applied to newly inserted blank pages (and, when changed via
    /// `set_blank_pattern`/`set_pattern_spacing`, retroactively to the current
    /// blank page).
    blank_pattern: PagePattern,
    blank_pattern_spacing: f64,
    /// Multi-selected annotations for the Lasso tool: (page, ids).
    lasso_selected: Option<(usize, Vec<Uuid>)>,
    /// When the arrow keys last moved the selection, and which it was.
    nudged: Option<(Instant, (usize, Vec<Uuid>))>,
    /// Widget-space point where a Lasso-tool press began.
    lasso_press: Option<(f64, f64)>,
    /// (page, x, y) in page-local points where the press landed - promoted to
    /// `lasso_op` once the drag exceeds the threshold (mirrors `drag_start` ->
    /// `dragging`).
    lasso_start: Option<(usize, f64, f64)>,
    /// Whether the current Lasso press picked what is selected. Such a
    /// press only selects: moving it takes a new press, so picking
    /// something never moves it by accident.
    lasso_picked: bool,
    /// The in-progress Lasso gesture, once the drag has exceeded the threshold.
    lasso_op: Option<LassoOp>,
    /// Which shape a new Lasso-tool drag builds: rectangle marquee or freeform.
    lasso_shape: LassoShape,
    /// Bumped whenever a different document is put on the canvas, so caches
    /// keyed by page index (the sidebar's thumbnails) can tell documents apart.
    doc_epoch: u64,
    /// Goes up whenever the pages are laid out anew (added, removed,
    /// moved, resized, turned, zoomed), so lists that follow the pages
    /// know when to look again.
    layout_revision: u64,
    /// Where each page's top edge is in the drawing area, and after the
    /// last one where the content ends (see `page_tops`); with the
    /// content's size. Laid out anew in `update_layout`.
    tops: Vec<f64>,
    content: (f64, f64),
    /// Whether a selection drag also takes objects it only touches (true) or
    /// just the ones it fully encloses (false).
    select_touching: bool,
    /// The invisible grid newly placed and drawn objects snap to.
    snap: SnapGrid,
    /// Whether straight-ish pen and highlighter strokes are straightened.
    straighten: bool,
    /// Whether a pen or highlighter stroke held still at its end becomes
    /// a shape (`recognize_shape`).
    hold_shapes: bool,
    /// The timer watching the stroke being drawn for a resting pen.
    hold_tick: Option<glib::SourceId>,
    /// Whether pen strokes follow the stylus pressure (off: even width).
    pressure_enabled: bool,
    /// Whether a page grows to take strokes written past its edge.
    grow_pages: bool,
    /// The keyboard shortcuts (the canvas handles undo, redo and zoom).
    keymap: Keymap,
    /// Whether the pointer is just past a page's edge (showing a resize
    /// cursor).
    hover_edge: bool,
    /// A drag on a page's right or bottom edge that changes its margins.
    edge_drag: Option<EdgeDrag>,
    /// Whether a finger on a touchscreen draws like the stylus (true) or
    /// scrolls the pages (false - then only the stylus and mouse draw).
    touch_draws: bool,
    /// A zoom gesture in progress, shown by scaling what is on screen.
    live_zoom: Option<LiveZoom>,
    /// Set while presenting: one page at a time, fitted to the view.
    presenting: Option<Presenting>,
    /// The laser pointer, while it is on (only while presenting).
    laser: Option<Laser>,
    /// Night mode: the pages are shown with light and dark swapped (see
    /// `Canvas::set_night`).
    night: bool,
    /// A canvas only to read in (see `Canvas::new_reader`).
    read_only: bool,
    /// Whether the next redraw may render one page sharp that is still
    /// shown from before a zoom change.
    refine_ready: bool,
    /// The pages whose backgrounds the PDF worker is rendering, with what
    /// for (see `request_backgrounds`).
    rendering: HashMap<usize, (BackgroundKey, RenderTicket)>,
    /// Device pixels per logical pixel on the screen the canvas is on:
    /// pages are rendered at `zoom * scale` (see `State::render_zoom`) and
    /// drawn scaled down, so they are sharp on a HiDPI screen.
    scale: f64,
    /// The pointer over the pages, in the drawing area's coordinates.
    pointer: Option<(f64, f64)>,
    /// The stylus pressure of the latest pointer event (1 for a mouse).
    pressure: f64,
    /// While a stroke is made with the stylus's eraser end: the tool to go
    /// back to after it.
    eraser_end: Option<Tool>,
    /// Whether the stylus's eraser was in use at the latest pointer event.
    eraser_held: bool,
    /// A scroll position asked for (`set_view_position`) that the view
    /// hasn't reached yet, because the layout hasn't caught up.
    pending_view: Option<ViewPosition>,
    /// How the zoom is fitted to the view, if it is, and to which size.
    fit: Option<Fit>,
    fitted_view: (f64, f64),
    /// Set while the zoom changes because the view's size did (see `refit`).
    refitting: bool,
    /// See `set_side_room`.
    side_room: f64,
    /// The layer new marks go on (see `active_layer`).
    active_layer: Uuid,
    /// Whether the snap grid is drawn over the pages (on screen only).
    show_grid: bool,
    /// Rectangles and ellipses are drawn with equal sides: squares, circles.
    shape_regular: bool,
    /// Shift / Alt as of the latest pointer event. Shift keeps proportions
    /// (resize, shapes); Alt suspends snapping and straightening.
    shift: bool,
    alt: bool,
}

/// An invisible grid: lines every `size` points, the first one `offset`
/// points in from the page's left and top edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapGrid {
    pub enabled: bool,
    pub size: f64,
    pub offset: f64,
}

impl Default for SnapGrid {
    fn default() -> Self {
        Self { enabled: false, size: 10.0, offset: 0.0 }
    }
}

impl SnapGrid {
    pub const MIN_SIZE: f64 = 2.0;
    pub const MAX_SIZE: f64 = 100.0;

    /// The grid line nearest to `v` that lies within `0..=max`.
    fn coord(&self, v: f64, max: f64) -> f64 {
        let size = self.size.clamp(Self::MIN_SIZE, Self::MAX_SIZE);
        let mut snapped = self.offset + ((v - self.offset) / size).round() * size;
        while snapped > max + 1e-6 {
            snapped -= size;
        }
        while snapped < -1e-6 {
            snapped += size;
        }
        // A page narrower than one cell has no grid line on it at all.
        if snapped > max + 1e-6 { v.clamp(0.0, max) } else { snapped }
    }

    fn point(&self, (x, y): (f64, f64), (pw, ph): (f64, f64)) -> (f64, f64) {
        (self.coord(x, pw), self.coord(y, ph))
    }
}

/// Where an insert/delete acts relative to the current page.
#[derive(Clone, Copy)]
pub enum Relative {
    Before,
    After,
}

/// The selectable tools.
#[derive(Clone, Copy, PartialEq)]
pub enum Tool {
    Select,
    Text,
    Pen,
    /// Highlighter: like the pen, but with translucent strokes (own color/width defaults).
    Marker,
    Eraser,
    Shape,
    /// Rectangle multi-select: drag a marquee to select strokes/shapes/text,
    /// then move or bulk-restyle the group, or delete it.
    Lasso,
    Markdown,
    /// A box dedicated to a single LaTeX expression - no `$...$` needed.
    Latex,
}

/// An in-progress Lasso-tool gesture.
enum LassoOp {
    /// Rectangle marquee from `start` to `current` (page-local points).
    Rect { page: usize, start: (f64, f64), current: (f64, f64) },
    /// Freeform lasso: the traced path so far (page-local points). Selection
    /// is decided on release by testing each annotation's bounds-center
    /// against this path (`point_in_polygon`), not by intersection like Rect.
    Freeform { page: usize, points: Vec<(f64, f64)> },
    /// Group-dragging the lifted annotations; `orig` is the pre-drag snapshot,
    /// parallel to `lifted` by index, and translated fresh from it each frame.
    /// `at`, parallel too: where among the page's annotations each belongs.
    Move { page: usize, orig: Vec<AnnotationKind>, lifted: Vec<Annotation>, at: Vec<usize> },
    /// Resizing the lifted annotations by dragging corner `corner` of their
    /// frame (`bounds` as it was at the start); the opposite corner stays
    /// put. `uniform`: the group holds something that has one size rather
    /// than a width and a height (text, an image), so both axes scale alike.
    Scale {
        page: usize,
        orig: Vec<AnnotationKind>,
        lifted: Vec<Annotation>,
        at: Vec<usize>,
        bounds: (f64, f64, f64, f64),
        corner: usize,
        uniform: bool,
    },
}

/// Which shape a Lasso-tool drag draws to build a new selection - or, for
/// `Text`, that the drag picks out PDF text instead of objects.
#[derive(Clone, Copy, PartialEq)]
pub enum LassoShape {
    Rect,
    Freeform,
    Text,
}

/// Presenting: the pages are laid out a view's height apart, each fitted
/// into it and centered, so the view shows exactly one; see
/// `Canvas::start_presenting`.
#[derive(Clone, Copy, Debug)]
struct Presenting {
    /// The page on show.
    page: usize,
    /// The zoom to go back to afterwards.
    zoom_before: f64,
    /// The view's size the pages are fitted to.
    view: (f64, f64),
}

/// The laser pointer: a red dot where the pointer is, and while it is
/// pressed a glowing trail that fades away (`LASER_FADE`). Points are in
/// the drawing area's coordinates. Nothing of it goes into the document.
#[derive(Default, Debug)]
struct Laser {
    at: Option<(f64, f64)>,
    /// Where the pointer was pressed down, while it is.
    pressed: Option<(f64, f64)>,
    /// The trail, oldest first, each point with when it was made; `None`
    /// between two strokes of it.
    trail: Vec<Option<((f64, f64), std::time::Instant)>>,
    /// Whether a tick callback is fading the trail.
    fading: bool,
}

/// How long the laser pointer's trail takes to fade away.
const LASER_FADE: Duration = Duration::from_millis(1000);

/// Callbacks run (debounced) after the canvas redraws - see `connect_changed`.
type Listeners = Rc<RefCell<Vec<Rc<dyn Fn()>>>>;
type MenuListeners = Rc<RefCell<Vec<Rc<dyn Fn((f64, f64), (usize, f64, f64))>>>>;
type FlagListeners = Rc<RefCell<Vec<Rc<dyn Fn(bool)>>>>;
type LayerListeners = Rc<RefCell<Vec<Rc<dyn Fn(&Layer)>>>>;

#[derive(Clone)]
pub struct Canvas {
    pub root: gtk::ScrolledWindow,
    area: PageArea,
    state: Rc<RefCell<State>>,
    listeners: Listeners,
    /// Callbacks run right after the zoom changed - see `connect_zoomed`.
    zoom_listeners: Listeners,
    /// Told whether the stylus's eraser is in use (see `connect_eraser_held`).
    eraser_listeners: FlagListeners,
    /// See `connect_select_wanted`.
    select_listeners: Listeners,
    /// See `connect_menu`.
    menu_listeners: MenuListeners,
    /// See `connect_layer_closed`.
    layer_listeners: LayerListeners,
}

impl Canvas {
    /// A canvas only to read in: pages scroll and zoom, and a drag picks
    /// out PDF text to copy, but nothing on them can be changed.
    pub fn new_reader() -> Self {
        let canvas = Canvas::new();
        {
            let mut st = canvas.state.borrow_mut();
            st.read_only = true;
            st.tool = Tool::Lasso;
            st.lasso_shape = LassoShape::Text;
        }
        canvas.update_cursor();
        canvas
    }

    pub fn new() -> Self {
        let area = PageArea::new();
        area.set_focusable(true);
        let root = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&area)
            .build();

        // Stop the ScrolledWindow from scrolling to the top whenever the canvas
        // grabs keyboard focus (e.g. on click to place text).
        if let Some(viewport) = root.child().and_downcast::<gtk::Viewport>() {
            viewport.set_scroll_to_focus(false);
        }

        let state = Rc::new(RefCell::new(State {
            doc: None,
            pdf: None,
            zoom: 1.0,
            cache: PageCache::default(),
            page_texts: TextCache::default(),
            search_texts: HashMap::new(),
            searches: 0,
            ink_texts: HashMap::new(),
            reading_ink: false,
            search: None,
            crop: None,
            outlines: HashMap::new(),
            pdf_selection: None,
            pdf_selecting: false,
            nudged: None,
            search_listener: None,
            place_kind: None,
            editing: None,
            current: 0,
            drag_start: None,
            dragging: None,
            text_drag: None,
            selected: None,
            text_size: TEXT_SIZE,
            text_style: TextStyle::default(),
            history: History::default(),
            edit_baseline: None,
            tool: Tool::Select,
            draw_op: None,
            draw_origin: (0.0, 0.0),
            pen_color: Color::BLACK,
            pen_width: PEN_WIDTH,
            pen_dash: LineStyle::Solid,
            marker_color: MARKER_COLOR,
            marker_width: MARKER_WIDTH,
            shape_kind: ShapeKind::Rectangle,
            shape_color: Color::BLACK,
            shape_width: SHAPE_WIDTH,
            shape_dash: LineStyle::Solid,
            shape_fill: ShapeFill::NONE,
            eraser_width: ERASER_WIDTH,
            eraser_partial: false,
            blank_pattern: PagePattern::Plain,
            blank_pattern_spacing: DEFAULT_PATTERN_SPACING,
            lasso_selected: None,
            lasso_press: None,
            lasso_start: None,
            lasso_picked: false,
            lasso_op: None,
            lasso_shape: LassoShape::Rect,
            doc_epoch: 0,
            layout_revision: 0,
            tops: Vec::new(),
            content: (0.0, 0.0),
            select_touching: true,
            snap: SnapGrid::default(),
            straighten: true,
            hold_shapes: true,
            hold_tick: None,
            pressure_enabled: false,
            grow_pages: false,
            keymap: Keymap::default(),
            hover_edge: false,
            edge_drag: None,
            pressure: 1.0,
            eraser_end: None,
            eraser_held: false,
            pending_view: None,
            fit: None,
            fitted_view: (0.0, 0.0),
            refitting: false,
            side_room: PAGE_GAP / 2.0,
            active_layer: Uuid::nil(),
            touch_draws: false,
            live_zoom: None,
            presenting: None,
            night: false,
            laser: None,
            read_only: false,
            refine_ready: false,
            rendering: HashMap::new(),
            scale: 1.0,
            pointer: None,
            show_grid: false,
            shape_regular: false,
            shift: false,
            alt: false,
        }));

        // Everything that changes what the canvas shows ends in a redraw, so
        // the draw function is the one place that sees every change: document
        // edits, the selection, zoom, the current page. Listeners hear about
        // it shortly afterwards, once per burst of redraws.
        let listeners: Listeners = Rc::new(RefCell::new(Vec::new()));
        {
            let state = state.clone();
            let listeners = listeners.clone();
            let pending = Rc::new(Cell::new(false));
            let this = area.downgrade();
            let frames = RefCell::new(crate::engine::perf::Frames::default());
            area.set_painter(root.hadjustment(), root.vadjustment(), move |ctx, width, view| {
                let Some(area) = this.upgrade() else {
                    return;
                };
                let began = std::time::Instant::now();
                // Rendered anew for another screen scale.
                let scale = f64::from(area.scale_factor().max(1));
                {
                    let mut st = state.borrow_mut();
                    if st.scale != scale {
                        st.scale = scale;
                        st.cache.reset();
                        for (_, (_, ticket)) in st.rendering.drain() {
                            ticket.cancel();
                        }
                    }
                }
                let _ = ctx.save();
                let frame = draw(&state, ctx, width, view);
                let _ = ctx.restore();
                if let Some(laser) = state.borrow().laser.as_ref() {
                    draw_laser(ctx, laser);
                }
                if crate::engine::perf::enabled() {
                    frames.borrow_mut().frame(began, began.elapsed());
                }
                // Pages still shown from before a zoom change are rendered
                // sharp one per frame, after this one is on screen.
                if frame.unsharp {
                    let (state, area) = (state.clone(), area.clone());
                    glib::idle_add_local_once(move || {
                        state.borrow_mut().refine_ready = true;
                        area.queue_draw();
                    });
                }
                request_backgrounds(&state, area.upcast_ref(), &frame.wanted);
                if !pending.replace(true) {
                    let listeners = listeners.clone();
                    let pending = pending.clone();
                    glib::timeout_add_local_once(NOTIFY_DELAY, move || {
                        pending.set(false);
                        let current: Vec<Rc<dyn Fn()>> = listeners.borrow().clone();
                        for listener in current {
                            listener();
                        }
                    });
                }
            });
        }

        let canvas = Self { root, area, state, listeners,
            zoom_listeners: Rc::new(RefCell::new(Vec::new())),
            eraser_listeners: Rc::new(RefCell::new(Vec::new())),
            select_listeners: Rc::default(),
            menu_listeners: Rc::default(),
            layer_listeners: Rc::default(),
        };
        canvas.attach_input();
        canvas
    }

    fn attach_input(&self) {
        let click = gtk::GestureClick::new();
        {
            let this = self.clone();
            click.connect_pressed(move |gesture, n_press, x, y| {
                // The laser pointer only points.
                if this.laser_on() {
                    return;
                }
                let ctrl = gesture.current_event_state().contains(gdk::ModifierType::CONTROL_MASK);
                this.note_modifiers(gesture.current_event_state());
                this.on_click(n_press, x, y, ctrl);
            });
        }
        self.area.add_controller(click);

        let keys = gtk::EventControllerKey::new();
        {
            let this = self.clone();
            keys.connect_key_pressed(move |_, keyval, _, state| this.on_key(keyval, state));
        }
        self.area.add_controller(keys);

        let drag = gtk::GestureDrag::new();
        {
            let this = self.clone();
            drag.connect_drag_begin(move |gesture, x, y| {
                // A finger scrolls instead of drawing, unless set otherwise:
                // letting go of the sequence hands it to the scrolled window.
                if !this.state.borrow().touch_draws && is_touchscreen(gesture.current_event()) {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                if let Some(laser) = this.state.borrow_mut().laser.as_mut() {
                    laser.pressed = Some((x, y));
                    laser.at = Some((x, y));
                    laser.trail.push(None);
                    laser.trail.push(Some(((x, y), std::time::Instant::now())));
                    return;
                }
                this.note_modifiers(gesture.current_event_state());
                this.note_pressure(gesture.current_event());
                // The stylus's eraser end erases, whatever tool is chosen
                // (the tool rail follows; this is for a canvas without one).
                this.note_eraser(gesture.current_event(), gesture.current_event_state());
                if is_eraser_end(gesture.current_event(), gesture.current_event_state()) {
                    let mut st = this.state.borrow_mut();
                    if !st.read_only && st.tool != Tool::Eraser {
                        st.eraser_end = Some(st.tool);
                        st.tool = Tool::Eraser;
                    }
                }
                this.on_drag_begin(x, y);
            });
        }
        {
            let this = self.clone();
            drag.connect_drag_update(move |gesture, ox, oy| {
                let pointed = this.state.borrow_mut().laser.as_mut().map(|laser| {
                    if let Some((x, y)) = laser.pressed {
                        laser.at = Some((x + ox, y + oy));
                        laser.trail.push(Some(((x + ox, y + oy), std::time::Instant::now())));
                    }
                });
                if pointed.is_some() {
                    this.fade_laser();
                    return;
                }
                this.note_modifiers(gesture.current_event_state());
                this.note_pressure(gesture.current_event());
                this.on_drag_update(ox, oy);
            });
        }
        {
            let this = self.clone();
            drag.connect_drag_end(move |_, _, _| {
                if let Some(laser) = this.state.borrow_mut().laser.as_mut() {
                    laser.pressed = None;
                    return;
                }
                this.on_drag_end();
                let back = this.state.borrow_mut().eraser_end.take();
                if let Some(tool) = back {
                    this.state.borrow_mut().tool = tool;
                }
            });
        }
        self.area.add_controller(drag);

        // Hovering a selection shows what a drag there would do.
        let motion = gtk::EventControllerMotion::new();
        {
            let this = self.clone();
            motion.connect_motion(move |motion, x, y| {
                this.state.borrow_mut().pointer = Some((x, y));
                // Hovering, so not in the middle of a stroke.
                if this.state.borrow().dragging.is_none() && this.state.borrow().draw_op.is_none() {
                    this.note_eraser(motion.current_event(), motion.current_event_state());
                }
                if let Some(laser) = this.state.borrow_mut().laser.as_mut() {
                    laser.at = Some((x, y));
                    this.area.queue_draw();
                    return;
                }
                this.on_hover(x, y);
            });
        }
        {
            let this = self.clone();
            motion.connect_enter(move |_, x, y| this.state.borrow_mut().pointer = Some((x, y)));
        }
        {
            let this = self.clone();
            motion.connect_leave(move |_| {
                let mut st = this.state.borrow_mut();
                st.pointer = None;
                if let Some(laser) = st.laser.as_mut() {
                    laser.at = None;
                    this.area.queue_draw();
                }
            });
        }
        self.area.add_controller(motion);

        // Right-click drag: resizes a Latex box instead of moving it. A
        // separate gesture bound to the secondary button, so it never
        // competes with the plain (left-click) move drag above; update/end
        // are shared with it since both just react to `state.dragging`.
        // A right-click that doesn't move opens the menu; `press` is where
        // it was while that is still open.
        let press: Rc<Cell<Option<(f64, f64)>>> = Rc::default();
        let resize_drag = gtk::GestureDrag::builder().button(gdk::BUTTON_SECONDARY).build();
        {
            let (this, press) = (self.clone(), press.clone());
            resize_drag.connect_drag_begin(move |gesture, x, y| {
                // A stylus's barrel button erases (see `note_eraser`).
                let stylus = gesture.current_event().is_some_and(|e| e.device_tool().is_some());
                if stylus {
                    this.on_resize_drag_begin(x, y);
                }
                press.set((!stylus).then_some((x, y)));
            });
        }
        {
            let (this, press) = (self.clone(), press.clone());
            resize_drag.connect_drag_update(move |_, ox, oy| {
                if let Some((x, y)) = press.get() {
                    if ox * ox + oy * oy < DRAG_THRESHOLD_SQ {
                        return;
                    }
                    press.set(None);
                    this.on_resize_drag_begin(x, y);
                }
                this.on_drag_update(ox, oy);
            });
        }
        {
            let this = self.clone();
            resize_drag.connect_drag_end(move |_, _, _| match press.take() {
                Some((x, y)) => this.open_menu(x, y),
                None => this.on_drag_end(),
            });
        }
        self.area.add_controller(resize_drag);

        // Track which page is in view so the current-page frame follows
        // scrolling, and draw what scrolls into view.
        {
            let this = self.clone();
            self.root.vadjustment().connect_value_changed(move |_| {
                this.area.queue_draw();
                this.recompute_current();
            });
        }
        {
            // The middle of the view moves with its height too (a window
            // still growing as it opens, say).
            let this = self.clone();
            self.root.vadjustment().connect_page_size_notify(move |_| this.recompute_current());
        }
        {
            let area = self.area.clone();
            self.root.hadjustment().connect_value_changed(move |_| area.queue_draw());
        }
        // Presenting, or fitted to it, the pages follow the view's size
        // (going full screen, say). The size changes while GTK lays the window out, when a new
        // size or place for the area would get lost: so right after that.
        for adjustment in [self.root.hadjustment(), self.root.vadjustment()] {
            let this = self.clone();
            adjustment.connect_page_size_notify(move |_| {
                let view = (this.root.hadjustment().page_size(), this.root.vadjustment().page_size());
                let (presenting, fitted) = {
                    let st = this.state.borrow();
                    (st.presenting.is_some_and(|p| p.view != view), st.fit.is_some() && st.fitted_view != view)
                };
                if presenting || fitted {
                    let this = this.clone();
                    glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                        this.fit_presentation();
                        this.refit();
                        glib::ControlFlow::Break
                    });
                }
            });
        }

        // Repaint the backdrop when the light/dark theme changes.
        let area = self.area.clone();
        adw::StyleManager::default().connect_dark_notify(move |_| area.queue_draw());

        // Two fingers zoom, on a touchscreen or a touchpad, around the point
        // between them.
        let pinch = gtk::GestureZoom::new();
        pinch.set_propagation_phase(gtk::PropagationPhase::Capture);
        // While the fingers move only the picture on screen is scaled; the
        // pages are laid out and rendered anew once, when they lift.
        {
            let this = self.clone();
            pinch.connect_begin(move |gesture, _| {
                let (x, y) = gesture.bounding_box_center().unwrap_or((0.0, 0.0));
                this.begin_live_zoom(x, y);
            });
        }
        {
            let this = self.clone();
            pinch.connect_scale_changed(move |gesture, scale| {
                let (x, y) = gesture.bounding_box_center().unwrap_or((0.0, 0.0));
                this.update_live_zoom(scale, x, y);
            });
        }
        {
            let this = self.clone();
            pinch.connect_end(move |_, _| this.end_live_zoom());
        }
        {
            let this = self.clone();
            pinch.connect_cancel(move |_, _| this.end_live_zoom());
        }
        self.root.add_controller(pinch);

        // Ctrl + scrolling zooms instead of scrolling, around the pointer:
        // a mouse wheel a step per notch, a touchpad smoothly with the
        // fingers (shown like a pinch, laid out once they rest). Capture
        // phase so we claim the event before the ScrolledWindow scrolls it.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let settle: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        // Presenting: how far the fingers have scrolled towards turning the
        // page, and until when a flick goes on without turning another.
        let turning: Rc<Cell<(f64, Option<std::time::Instant>)>> = Rc::new(Cell::new((0.0, None)));
        let this = self.clone();
        scroll.connect_scroll(move |ctrl, _dx, dy| {
            if this.is_presenting() {
                // A notch of the wheel turns a page; on a touchpad a stretch
                // of scrolling does, then nothing until the flick is over.
                let now = std::time::Instant::now();
                let (mut so_far, quiet_until) = turning.get();
                if ctrl.unit() == gdk::ScrollUnit::Surface {
                    if quiet_until.is_some_and(|until| now < until) {
                        turning.set((0.0, Some(now + PAGE_TURN_QUIET)));
                        return glib::Propagation::Stop;
                    }
                    so_far += dy;
                    if so_far.abs() >= PAGE_TURN_SCROLL {
                        this.present_step(so_far.signum() as isize);
                        turning.set((0.0, Some(now + PAGE_TURN_QUIET)));
                    } else {
                        turning.set((so_far, None));
                    }
                } else if dy != 0.0 {
                    this.present_step(dy.signum() as isize);
                }
                return glib::Propagation::Stop;
            }
            if !ctrl.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) {
                return glib::Propagation::Proceed;
            }
            let (x, y) = this.pointer_in_view();
            if ctrl.unit() == gdk::ScrollUnit::Surface {
                // Around where the pointer was when the fingers began.
                this.begin_live_zoom(x, y);
                let Some(live) = this.state.borrow().live_zoom else {
                    return glib::Propagation::Stop;
                };
                this.update_live_zoom(live.scale * (-dy * TOUCHPAD_ZOOM_RATE).exp(), live.start.0, live.start.1);
                if let Some(id) = settle.borrow_mut().take() {
                    id.remove();
                }
                let (this, again) = (this.clone(), settle.clone());
                *settle.borrow_mut() = Some(glib::timeout_add_local_once(ZOOM_SETTLE, move || {
                    again.borrow_mut().take();
                    this.end_live_zoom();
                }));
            } else if dy != 0.0 {
                this.zoom_around(this.zoom() * ZOOM_STEP.powf(-dy.signum()), x, y);
            }
            glib::Propagation::Stop
        });
        self.root.add_controller(scroll);
    }

    pub fn set_open_document(&self, open: OpenDocument) {
        self.set_open_document_with_caches(open, Zoom::WHOLE_PAGE, None);
    }

    /// Like `set_open_document`, but at the zoom the document was last
    /// shown at and with what the canvas kept for it then (see
    /// `take_open_document`), so its pages, texts and contents are there
    /// at once.
    pub fn set_open_document_with_caches(&self, open: OpenDocument, zoom: Zoom, caches: Option<Caches>) {
        let kept_fit = zoom.fit;
        {
            let mut st = self.state.borrow_mut();
            st.editing = None;
            st.drag_start = None;
            st.dragging = None;
            st.text_drag = None;
            st.selected = None;
            st.history = History::default();
            st.pending_view = None;
            // Not one of its layers: the top one is active (see `active_layer`).
            st.active_layer = Uuid::new_v4();
            st.edit_baseline = None;
            st.draw_op = None;
            st.lasso_selected = None;
            st.lasso_start = None;
            st.lasso_press = None;
            st.lasso_op = None;
            st.doc = Some(open.model);
            st.pdf = open.pdf;
            st.page_texts.clear();
            st.search_texts.clear();
            st.ink_texts.clear();
            st.outlines.clear();
            st.pdf_selection = None;
            st.pdf_selecting = false;
            // Fitted to the view as it is now, if that is known already.
            let view = self.view_size();
            let page = st.doc.as_ref().and_then(|d| d.pages.first()).map_or(A4, |p| (p.width, p.height));
            let (zoom, fitted) = match zoom.fit {
                Some(fit) if view.0 >= 1.0 && view.1 >= 1.0 && zoom.view != view => {
                    (fitting_zoom(fit, page, view, st.side_room), view)
                }
                _ => (zoom.at, zoom.view),
            };
            st.fit = kept_fit;
            st.fitted_view = fitted;
            st.zoom = zoom;
            st.cache.clear();
            for (_, (_, ticket)) in st.rendering.drain() {
                ticket.cancel();
            }
            if let Some(caches) = caches {
                // Undo and redo go on where they left off, on the same layer.
                st.history = caches.history;
                st.active_layer = caches.active_layer;
                // Renders kept at another zoom (or screen scale) would be
                // the wrong size.
                if caches.render_zoom == zoom * st.scale {
                    st.cache = caches.cache;
                    st.page_texts = caches.page_texts;
                    st.search_texts = caches.search_texts;
                    st.outlines = caches.outlines;
                }
            }
            st.doc_epoch += 1;
        }
        self.update_layout();
        self.set_view_position(ViewPosition::TOP);
        // A search that is on carries over to the document now shown.
        if let Some(query) = self.search_query() {
            self.search(&query);
        }
    }

    /// Runs `f` shortly after the canvas has redrawn - that is, after anything
    /// about the document, the selection, the zoom or the current page may
    /// have changed. Calls are debounced (see `NOTIFY_DELAY`); `f` should read
    /// whatever it shows back from the canvas.
    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        self.listeners.borrow_mut().push(Rc::new(f));
    }

    /// Runs `f` right after every change of the zoom (once a pinch ends).
    /// Runs `f(true)` when the stylus's eraser comes into use (its eraser
    /// end, or a barrel button held, over the pages) and `f(false)` when
    /// the pen is back (its tip without a button, or a mouse), so the
    /// chosen tool can follow.
    pub fn connect_eraser_held(&self, f: impl Fn(bool) + 'static) {
        self.eraser_listeners.borrow_mut().push(Rc::new(f));
    }

    /// Notes from `event` whether the stylus's eraser is in use, and tells
    /// the `connect_eraser_held` listeners when that changed. Touches don't
    /// count either way.
    fn note_eraser(&self, event: Option<gdk::Event>, state: gdk::ModifierType) {
        let Some(event) = event else {
            return;
        };
        if is_touchscreen(Some(event.clone())) {
            return;
        }
        let held = is_eraser_end(Some(event), state);
        if self.state.borrow().eraser_held == held {
            return;
        }
        self.state.borrow_mut().eraser_held = held;
        let current: Vec<Rc<dyn Fn(bool)>> = self.eraser_listeners.borrow().clone();
        for listener in current {
            listener(held);
        }
    }

    pub fn connect_zoomed(&self, f: impl Fn() + 'static) {
        self.zoom_listeners.borrow_mut().push(Rc::new(f));
    }

    /// Whether the document on the canvas differs from `other`. Unlike
    /// `document()`, this neither clones it nor commits an active text edit,
    /// so it is safe to call from a change listener.
    pub fn differs_from(&self, other: Option<&Document>) -> bool {
        let st = self.state.borrow();
        let differs = |doc: &Document| other != Some(doc);
        if anything_lifted(&st) {
            return whole_document(&st).as_ref().is_some_and(differs);
        }
        st.doc.as_ref().is_some_and(differs)
    }

    /// Identifies the document currently on the canvas: changes whenever
    /// another one is loaded or switched to.
    pub fn doc_epoch(&self) -> u64 {
        self.state.borrow().doc_epoch
    }

    /// Changes whenever another document is on show or the pages are laid
    /// out anew; equal means the pages, their order and sizes are as they
    /// were (their annotations may have changed).
    pub fn layout_key(&self) -> (u64, u64) {
        let st = self.state.borrow();
        (st.doc_epoch, st.layout_revision)
    }

    pub fn can_undo(&self) -> bool {
        !self.state.borrow().history.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.state.borrow().history.redo.is_empty()
    }

    /// The document as it is now, for saving: with what is being typed or
    /// dragged in its place, and without ending that.
    pub fn document(&self) -> Option<Document> {
        whole_document(&self.state.borrow())
    }

    /// Takes the document + pdf handle out of the canvas (e.g. when switching away
    /// from a tab), leaving the canvas without an open document. Unlike
    /// `document()`, this does not clone: the pdf handle isn't `Clone`.
    pub fn take_open_document(&self) -> Option<(OpenDocument, Caches)> {
        self.commit_editing();
        let mut st = self.state.borrow_mut();
        let model = st.doc.take()?;
        let pdf = st.pdf.take();
        for (_, (_, ticket)) in st.rendering.drain() {
            ticket.cancel();
        }
        let caches = Caches {
            render_zoom: st.render_zoom(),
            cache: std::mem::take(&mut st.cache),
            page_texts: std::mem::take(&mut st.page_texts),
            search_texts: std::mem::take(&mut st.search_texts),
            outlines: std::mem::take(&mut st.outlines),
            history: std::mem::take(&mut st.history),
            active_layer: st.active_layer,
        };
        Some((OpenDocument { model, pdf }, caches))
    }

    /// Whether something is being drawn, typed or dragged right now.
    pub fn is_busy(&self) -> bool {
        let st = self.state.borrow();
        anything_lifted(&st)
            || st.draw_op.is_some()
            || st.lasso_op.is_some()
            || st.edge_drag.is_some()
            || st.drag_start.is_some()
            || st.pdf_selecting
            || st.presenting.is_some()
            || st.live_zoom.is_some()
    }

    /// Brings the changes in `theirs` since `base` into the document, as
    /// one step to undo, with the page in view staying there. Returns how
    /// many marks and pages are there twice for it (see `merge::Merged`).
    pub fn merge_in(&self, base: Option<&Document>, theirs: &Document) -> anyhow::Result<usize> {
        self.commit_editing();
        self.settle_drag();
        let current = self.current_index();
        let kept_twice = {
            let mut st = self.state.borrow_mut();
            let State { doc, pdf, history, cache, selected, lasso_selected, .. } = &mut *st;
            let Some(ours) = doc.as_mut() else {
                return Ok(0);
            };
            let Merged { doc: merged, kept_twice } = merge(base, ours, theirs);
            if merged == *ours {
                return Ok(0);
            }
            // The renderers first: a PDF that can't be opened must not end
            // up in the document.
            let new: Vec<_> = merged.sources().skip(ours.sources().count()).map(|s| s.bytes.clone()).collect();
            match pdf.as_mut() {
                Some(pdf) => {
                    for bytes in new {
                        pdf.add_source(bytes)?;
                    }
                }
                None => *pdf = PdfDocument::from_sources(new)?,
            }
            let shown = ours.pages.get(current).map(|p| p.id);
            for index in 0..ours.pages.len().max(merged.pages.len()) {
                if ours.pages.get(index) != merged.pages.get(index) {
                    cache.remove(&index);
                }
            }
            if ours.layers != merged.layers {
                cache.clear();
            }
            let before = std::mem::replace(ours, merged);
            history.record(before.pages);
            *selected = None;
            *lasso_selected = None;
            let now = ours.pages.iter().position(|p| Some(p.id) == shown);
            (kept_twice, now.filter(|&now| now != current))
        };
        let (kept_twice, moved_to) = kept_twice;
        self.update_layout();
        self.pages_rearranged();
        if let Some(index) = moved_to {
            self.scroll_to_page(index);
        }
        Ok(kept_twice)
    }

    /// Pushes the current page state onto the undo stack before a mutation.
    fn record_change(&self) {
        let mut st = self.state.borrow_mut();
        let snapshot = st.doc.as_ref().map(|d| d.pages.clone());
        if let Some(snapshot) = snapshot {
            st.history.record(snapshot);
        }
    }

    /// A slider for the selection's look was pressed (or a key on it): what
    /// it changes until the next press is one undo entry.
    pub fn begin_slide(&self) {
        self.state.borrow_mut().history.slide = Slide::Pressed;
    }

    /// Remembers the page state at the start of an edit session so the whole
    /// session becomes a single undo entry (recorded on commit, if it changed).
    fn begin_edit_session(&self) {
        let mut st = self.state.borrow_mut();
        st.edit_baseline = st.doc.as_ref().map(|d| d.pages.clone());
    }

    /// Reverts to the previous page snapshot.
    pub fn undo(&self) {
        self.commit_editing();
        let changed = self.swap_history(false);
        if changed {
            self.update_layout();
            self.pages_rearranged();
        }
    }

    /// Re-applies a snapshot undone by `undo`.
    pub fn redo(&self) {
        self.commit_editing();
        let changed = self.swap_history(true);
        if changed {
            self.update_layout();
            self.pages_rearranged();
        }
    }

    /// Moves one step through history (redo if `forward`, else undo), swapping the
    /// stored snapshot in for the current pages. Returns whether anything changed.
    fn swap_history(&self, forward: bool) -> bool {
        let mut st = self.state.borrow_mut();
        let State { doc, history, selected, lasso_selected, cache, .. } = &mut *st;
        let Some(doc) = doc.as_mut() else {
            return false;
        };
        if !history.can_step(forward) {
            return false;
        }
        let current = std::mem::take(&mut doc.pages);
        let Some(prev) = history.step(current, forward) else {
            return false;
        };
        doc.pages = prev;
        *selected = None;
        // What the step took away can't stay selected.
        keep_selected(lasso_selected, &doc.pages);
        // Only the pages the step changed need rendering anew.
        let now = &doc.pages;
        let then = history.peek_opposite(forward);
        for index in 0..now.len().max(then.map_or(0, Vec::len)) {
            if then.and_then(|pages| pages.get(index)) != now.get(index) {
                cache.remove(&index);
            }
        }
        true
    }

    fn set_place_kind(&self, kind: Option<TextEditKind>) {
        if kind.is_none() {
            self.commit_editing();
        }
        self.state.borrow_mut().place_kind = kind;
        // Focus is grabbed on click (placing/editing the box), not here, so
        // toggling the tool does not make the ScrolledWindow jump to the top.
        self.area.queue_draw();
    }

    /// Selects the active tool.
    pub fn set_tool(&self, tool: Tool) {
        // Leaving Text/Markdown/Latex editing commits it; other tools have no pending state here.
        let kind = match tool {
            Tool::Text => Some(TextEditKind::Text),
            Tool::Markdown => Some(TextEditKind::Markdown),
            Tool::Latex => Some(TextEditKind::Latex),
            _ => None,
        };
        self.settle_drag();
        self.set_place_kind(kind);
        {
            let mut st = self.state.borrow_mut();
            st.tool = tool;
            // A selection belongs to the Select tool; it doesn't linger
            // while drawing or typing with another one.
            if tool != Tool::Lasso {
                st.lasso_selected = None;
                st.lasso_op = None;
                st.lasso_start = None;
                st.lasso_press = None;
            }
        }
        self.update_cursor();
        self.area.queue_draw();
    }

    /// Sets the font size for new text boxes and the one currently being edited.
    pub fn set_text_size(&self, size: f64) {
        {
            let mut st = self.state.borrow_mut();
            st.text_size = size;
            if let Some(ed) = st.editing.as_mut() {
                ed.size = size;
            }
        }
        self.update_cursor();
        self.area.queue_draw();
    }

    pub fn text_size(&self) -> f64 {
        self.state.borrow().text_size
    }

    /// If the current selection's kind matches `applies_to`, applies `f` to it
    /// (one undo entry). No-op otherwise - used so a color/width/kind control
    /// also restyles the current stroke/shape selection, not just future ones.
    fn apply_to_selected_if(&self, applies_to: fn(&AnnotationKind) -> bool, f: impl FnOnce(&mut AnnotationKind)) {
        let Some((page, id)) = self.state.borrow().selected else {
            return;
        };
        let applies = self
            .state
            .borrow()
            .doc
            .as_ref()
            .and_then(|d| d.pages.get(page))
            .and_then(|p| p.annotations.iter().find(|a| a.id == id))
            .is_some_and(|a| applies_to(&a.kind));
        if !applies {
            return;
        }
        self.record_change();
        let mut st = self.state.borrow_mut();
        if let Some(annotation) =
            st.doc.as_mut().and_then(|d| d.pages.get_mut(page)).and_then(|p| p.annotations.iter_mut().find(|a| a.id == id))
        {
            f(&mut annotation.kind);
        }
        st.cache.remove(&page);
        drop(st);
        self.area.queue_draw();
    }

    pub fn set_pen_color(&self, color: Color) {
        self.state.borrow_mut().pen_color = color;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Stroke(_)),
            move |k| {
                if let AnnotationKind::Stroke(s) = k {
                    s.color = color;
                }
            },
        );
    }

    pub fn pen_color(&self) -> Color {
        self.state.borrow().pen_color
    }

    pub fn set_pen_width(&self, width: f64) {
        self.state.borrow_mut().pen_width = width;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Stroke(_)),
            move |k| {
                if let AnnotationKind::Stroke(s) = k {
                    s.width = width;
                }
            },
        );
    }

    pub fn pen_width(&self) -> f64 {
        self.state.borrow().pen_width
    }

    /// How new pen strokes are drawn (and selected ones).
    pub fn set_pen_dash(&self, dash: LineStyle) {
        self.state.borrow_mut().pen_dash = dash;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Stroke(_)),
            move |k| {
                if let AnnotationKind::Stroke(s) = k {
                    s.dash = dash;
                }
            },
        );
    }

    pub fn pen_dash(&self) -> LineStyle {
        self.state.borrow().pen_dash
    }

    /// How new shapes' outlines are drawn (and selected ones').
    pub fn set_shape_dash(&self, dash: LineStyle) {
        self.state.borrow_mut().shape_dash = dash;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Shape(_)),
            move |k| {
                if let AnnotationKind::Shape(s) = k {
                    s.dash = dash;
                }
            },
        );
    }

    pub fn shape_dash(&self) -> LineStyle {
        self.state.borrow().shape_dash
    }

    pub fn set_marker_color(&self, color: Color) {
        self.state.borrow_mut().marker_color = color;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Stroke(_)),
            move |k| {
                if let AnnotationKind::Stroke(s) = k {
                    s.color = color;
                }
            },
        );
    }

    pub fn marker_color(&self) -> Color {
        self.state.borrow().marker_color
    }

    pub fn set_marker_width(&self, width: f64) {
        self.state.borrow_mut().marker_width = width;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Stroke(_)),
            move |k| {
                if let AnnotationKind::Stroke(s) = k {
                    s.width = width;
                }
            },
        );
    }

    pub fn marker_width(&self) -> f64 {
        self.state.borrow().marker_width
    }

    pub fn set_shape_kind(&self, kind: ShapeKind) {
        self.state.borrow_mut().shape_kind = kind;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Shape(_)),
            move |k| {
                if let AnnotationKind::Shape(s) = k {
                    // A polygon becomes the shape of its box.
                    s.corners.clear();
                    s.shape = kind;
                }
            },
        );
    }

    pub fn shape_kind(&self) -> ShapeKind {
        self.state.borrow().shape_kind
    }

    pub fn set_shape_color(&self, color: Color) {
        self.state.borrow_mut().shape_color = color;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Shape(_)),
            move |k| {
                if let AnnotationKind::Shape(s) = k {
                    s.color = color;
                }
            },
        );
    }

    pub fn shape_color(&self) -> Color {
        self.state.borrow().shape_color
    }

    pub fn set_shape_width(&self, width: f64) {
        self.state.borrow_mut().shape_width = width;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Shape(_)),
            move |k| {
                if let AnnotationKind::Shape(s) = k {
                    s.width = width;
                }
            },
        );
    }

    pub fn shape_width(&self) -> f64 {
        self.state.borrow().shape_width
    }

    /// How new rectangles and ellipses are filled (and selected ones).
    pub fn set_shape_fill(&self, fill: ShapeFill) {
        self.state.borrow_mut().shape_fill = fill;
        self.apply_to_selected_if(
            |k| matches!(k, AnnotationKind::Shape(_)),
            move |k| {
                if let AnnotationKind::Shape(s) = k {
                    s.fill = fill;
                }
            },
        );
    }

    /// Changes one side of the shape tool's fill.
    pub fn change_shape_fill(&self, change: FillChange) {
        self.set_shape_fill(self.shape_fill().with(change));
    }

    pub fn shape_fill(&self) -> ShapeFill {
        self.state.borrow().shape_fill
    }

    pub fn set_eraser_width(&self, width: f64) {
        self.state.borrow_mut().eraser_width = width;
        self.update_cursor();
    }

    pub fn eraser_width(&self) -> f64 {
        self.state.borrow().eraser_width
    }

    /// Whether the eraser cuts strokes apart (shapes become strokes for
    /// it) rather than taking them whole.
    pub fn set_eraser_partial(&self, partial: bool) {
        self.state.borrow_mut().eraser_partial = partial;
    }

    pub fn eraser_partial(&self) -> bool {
        self.state.borrow().eraser_partial
    }

    /// Sets the font color: becomes the color for newly typed characters and, while
    /// editing, recolors the current selection.
    pub fn set_text_color(&self, color: Color) {
        self.apply_style(move |s| s.color = color);
    }

    pub fn text_color(&self) -> Color {
        self.state.borrow().text_style.color
    }

    /// Sets the font family (see `set_text_color` for the new-text/selection split).
    pub fn set_text_font(&self, font: String) {
        self.apply_style(move |s| s.font = font.clone());
    }

    pub fn text_font(&self) -> String {
        self.state.borrow().text_style.font.clone()
    }

    pub fn toggle_bold(&self) {
        self.toggle_style(|s| s.bold, |s, on| s.bold = on);
    }

    pub fn toggle_italic(&self) {
        self.toggle_style(|s| s.italic, |s, on| s.italic = on);
    }

    pub fn toggle_underline(&self) {
        self.toggle_style(|s| s.underline, |s, on| s.underline = on);
    }

    pub fn toggle_strikethrough(&self) {
        self.toggle_style(|s| s.strikethrough, |s, on| s.strikethrough = on);
    }

    /// Flips a boolean style attribute. With a selection: turns it on unless every
    /// selected glyph already has it (then off), editor-style. Without a selection:
    /// flips it for newly typed characters.
    fn toggle_style(&self, get: impl Fn(&TextStyle) -> bool, set: impl Fn(&mut TextStyle, bool)) {
        if self.editing_source() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            let State { editing, text_style, .. } = &mut *st;
            match editing.as_mut().and_then(|ed| ed.selection().map(|sel| (ed, sel))) {
                Some((ed, (s, e))) => {
                    let target = !ed.glyphs[s..e].iter().all(|g| get(&g.style));
                    for g in &mut ed.glyphs[s..e] {
                        set(Rc::make_mut(&mut g.style), target);
                    }
                    set(text_style, target);
                }
                None => {
                    let target = !get(text_style);
                    set(text_style, target);
                }
            }
        }
        self.area.queue_draw();
    }

    /// Highlights the selected text in `color`, or removes the highlight if
    /// all of it is highlighted already. Selection-only: with nothing
    /// selected this does nothing.
    pub fn toggle_highlight(&self, color: Color) {
        if self.editing_source() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            if let Some(ed) = st.editing.as_mut()
                && let Some((start, end)) = ed.selection()
            {
                let all_marked = ed.glyphs[start..end].iter().all(|g| g.style.highlight.is_some());
                let highlight = (!all_marked).then_some(color);
                ed.style_selection(|s| s.highlight = highlight);
            }
        }
        self.area.queue_draw();
    }

    /// Updates the current typing style and applies the same change to the
    /// selection (of plain text: a Markdown or LaTeX box has no styles).
    fn apply_style(&self, f: impl Fn(&mut TextStyle)) {
        {
            let mut st = self.state.borrow_mut();
            f(&mut st.text_style);
            if let Some(ed) = st.editing.as_mut().filter(|ed| ed.kind == TextEditKind::Text) {
                ed.style_selection(&f);
            }
        }
        self.area.queue_draw();
    }

    /// The document's layers, the first at the bottom.
    pub fn layers(&self) -> Vec<Layer> {
        self.state.borrow().doc.as_ref().map(|d| d.layers.clone()).unwrap_or_default()
    }

    /// The layer new marks go on: the one chosen, or the top one if that
    /// isn't there (a document just opened).
    pub fn active_layer(&self) -> Uuid {
        let st = self.state.borrow();
        let Some(doc) = st.doc.as_ref() else {
            return Uuid::nil();
        };
        if doc.layers.iter().any(|l| l.id == st.active_layer) {
            st.active_layer
        } else {
            doc.layers.last().map_or(Uuid::nil(), |l| l.id)
        }
    }

    /// The active layer, if marks can go on it (shown and not locked).
    fn drawing_layer(&self) -> Option<Uuid> {
        let id = self.active_layer();
        let st = self.state.borrow();
        layer_editable(&st.doc.as_ref()?.layers, id).then_some(id)
    }

    /// `drawing_layer` for a mark about to be made: if there is none, the
    /// user is told why nothing happens (see `connect_layer_closed`).
    fn layer_to_draw(&self) -> Option<Uuid> {
        let layer = self.drawing_layer();
        if layer.is_none() {
            let active = self.active_layer();
            let closed = self.layers().into_iter().find(|l| l.id == active);
            let current = self.layer_listeners.borrow().clone();
            for (listener, layer) in current.iter().zip(closed.iter().cycle()) {
                listener(layer);
            }
        }
        layer
    }

    /// Runs `f` when something was to be drawn or put on the active layer,
    /// but that is hidden or locked: with the layer.
    pub fn connect_layer_closed(&self, f: impl Fn(&Layer) + 'static) {
        self.layer_listeners.borrow_mut().push(Rc::new(f));
    }

    pub fn set_active_layer(&self, id: Uuid) {
        self.state.borrow_mut().active_layer = id;
        self.layers_changed(false);
    }

    /// Adds a layer above the others and makes it the active one.
    pub fn add_layer(&self) -> Uuid {
        let id = Uuid::new_v4();
        {
            let mut st = self.state.borrow_mut();
            let Some(doc) = st.doc.as_mut() else {
                return id;
            };
            let taken = |n: usize| doc.layers.iter().any(|l| l.name == format!("Layer {n}"));
            let n = (doc.layers.len() + 1..).find(|&n| !taken(n)).unwrap_or(1);
            doc.layers.push(Layer { id, name: format!("Layer {n}"), visible: true, locked: false });
            st.active_layer = id;
        }
        self.layers_changed(false);
        id
    }

    /// Changes the layer `id` (its name, visibility or lock) with `f`.
    pub fn change_layer(&self, id: Uuid, f: impl FnOnce(&mut Layer)) {
        let shows_differently = {
            let mut st = self.state.borrow_mut();
            let Some(layer) = st.doc.as_mut().and_then(|d| d.layers.iter_mut().find(|l| l.id == id)) else {
                return;
            };
            let visible = layer.visible;
            f(layer);
            layer.visible != visible
        };
        self.layers_changed(shows_differently);
    }

    /// Moves the layer `id` one up (over the next) or down.
    pub fn move_layer(&self, id: Uuid, up: bool) {
        {
            let mut st = self.state.borrow_mut();
            let Some(doc) = st.doc.as_mut() else {
                return;
            };
            let Some(i) = doc.layers.iter().position(|l| l.id == id) else {
                return;
            };
            let j = if up { i + 1 } else { i.wrapping_sub(1) };
            if j >= doc.layers.len() {
                return;
            }
            doc.layers.swap(i, j);
        }
        self.layers_changed(true);
    }

    /// How many marks are on layer `id`.
    pub fn layer_mark_count(&self, id: Uuid) -> usize {
        let st = self.state.borrow();
        let Some(doc) = st.doc.as_ref() else {
            return 0;
        };
        let rank = layer_rank(&doc.layers, id);
        doc.pages.iter().flat_map(|p| &p.annotations).filter(|a| layer_rank(&doc.layers, a.layer) == rank).count()
    }

    /// Deletes the layer `id` with its marks (the marks can be brought back
    /// with Undo, onto the first layer); the last layer stays.
    pub fn delete_layer(&self, id: Uuid) {
        self.commit_editing();
        {
            let mut st = self.state.borrow_mut();
            let Some(doc) = st.doc.as_mut() else {
                return;
            };
            if doc.layers.len() < 2 || !doc.layers.iter().any(|l| l.id == id) {
                return;
            }
            let rank = layer_rank(&doc.layers, id);
            let has_marks = doc.pages.iter().flat_map(|p| &p.annotations).any(|a| layer_rank(&doc.layers, a.layer) == rank);
            let snapshot = has_marks.then(|| doc.pages.clone());
            let layers = doc.layers.clone();
            let on_layer = |a: &Annotation| layer_rank(&layers, a.layer) == rank;
            for page in doc.pages.iter_mut().filter(|p| p.annotations.iter().any(on_layer)) {
                page.annotations.retain(|a| !on_layer(a));
            }
            doc.layers.retain(|l| l.id != id);
            if let Some(snapshot) = snapshot {
                st.history.record(snapshot);
            }
        }
        self.layers_changed(true);
    }

    /// Whether there is a selection to move to another layer.
    pub fn has_selection(&self) -> bool {
        let st = self.state.borrow();
        st.selected.is_some() || st.lasso_selected.is_some()
    }

    /// Moves the selected marks onto the layer `id` (one undo step).
    pub fn move_selection_to_layer(&self, id: Uuid) {
        self.commit_editing();
        {
            let mut st = self.state.borrow_mut();
            let (page, ids): (usize, Vec<Uuid>) = match (&st.lasso_selected, st.selected) {
                (Some((page, ids)), _) => (*page, ids.clone()),
                (None, Some((page, id))) => (page, vec![id]),
                (None, None) => return,
            };
            let Some(doc) = st.doc.as_mut() else {
                return;
            };
            if !doc.layers.iter().any(|l| l.id == id) {
                return;
            }
            let snapshot = doc.pages.clone();
            let mut moved = false;
            if let Some(p) = doc.pages.get_mut(page) {
                for a in p.annotations.iter_mut().filter(|a| ids.contains(&a.id) && a.layer != id) {
                    a.layer = id;
                    moved = true;
                }
            }
            if moved {
                st.history.record(snapshot);
            }
        }
        self.layers_changed(true);
    }

    /// After the layers changed: a selection on a layer that can't be
    /// changed now is let go, and if what is shown changed (`redraw`), the
    /// pages and their thumbnails are put together again.
    fn layers_changed(&self, redraw: bool) {
        self.settle_drag();
        {
            let mut st = self.state.borrow_mut();
            let State { doc, selected, lasso_selected, lasso_op, cache, doc_epoch, .. } = &mut *st;
            if let Some(doc) = doc.as_ref() {
                let editable = |page: usize, id: Uuid| {
                    doc.pages
                        .get(page)
                        .and_then(|p| p.annotations.iter().find(|a| a.id == id))
                        .is_some_and(|a| layer_editable(&doc.layers, a.layer))
                };
                if selected.is_some_and(|(page, id)| !editable(page, id)) {
                    *selected = None;
                }
                if lasso_selected.as_ref().is_some_and(|(page, ids)| !ids.iter().all(|id| editable(*page, *id))) {
                    *lasso_selected = None;
                    *lasso_op = None;
                }
            }
            if redraw {
                cache.clear();
                // Thumbnails follow the epoch.
                *doc_epoch += 1;
            }
        }
        self.update_cursor();
        self.area.queue_draw();
    }

    /// Whether a Markdown or LaTeX box is being typed in: its text is
    /// source, rendered when done, so colors, fonts and inline styles
    /// don't apply to it.
    fn editing_source(&self) -> bool {
        self.state.borrow().editing.as_ref().is_some_and(|ed| ed.kind != TextEditKind::Text)
    }

    /// The style newly typed characters get: the chosen one for plain text,
    /// the plain default in a Markdown or LaTeX box (as its source is shown
    /// when edited again).
    fn typing_style(&self) -> TextStyle {
        if self.editing_source() { TextStyle::default() } else { self.state.borrow().text_style.clone() }
    }

    pub fn select_touching(&self) -> bool {
        self.state.borrow().select_touching
    }

    /// Whether a selection drag also takes objects it only touches.
    pub fn set_select_touching(&self, touching: bool) {
        self.state.borrow_mut().select_touching = touching;
        // Nothing on the canvas looks different, but a redraw is how the
        // controls showing this setting hear about it (`connect_changed`).
        self.area.queue_draw();
    }

    pub fn snap_grid(&self) -> SnapGrid {
        self.state.borrow().snap
    }

    pub fn set_snap_grid(&self, grid: SnapGrid) {
        let size = grid.size.clamp(SnapGrid::MIN_SIZE, SnapGrid::MAX_SIZE);
        self.state.borrow_mut().snap = SnapGrid { size, offset: grid.offset.clamp(0.0, size), ..grid };
        self.area.queue_draw();
    }

    pub fn straighten(&self) -> bool {
        self.state.borrow().straighten
    }

    /// Whether straight-ish pen and highlighter strokes are straightened.
    pub fn set_straighten(&self, straighten: bool) {
        self.state.borrow_mut().straighten = straighten;
        self.area.queue_draw();
    }

    pub fn hold_shapes(&self) -> bool {
        self.state.borrow().hold_shapes
    }

    /// Whether a stroke held still at its end becomes a shape.
    pub fn set_hold_shapes(&self, on: bool) {
        self.state.borrow_mut().hold_shapes = on;
    }

    pub fn touch_draws(&self) -> bool {
        self.state.borrow().touch_draws
    }

    /// Whether a finger draws (true) or scrolls (false).
    pub fn set_touch_draws(&self, draws: bool) {
        self.state.borrow_mut().touch_draws = draws;
    }

    pub fn pressure_enabled(&self) -> bool {
        self.state.borrow().pressure_enabled
    }

    /// Whether new pen strokes follow the stylus pressure. Strokes already
    /// drawn keep the widths they were drawn with.
    pub fn set_pressure_enabled(&self, enabled: bool) {
        self.state.borrow_mut().pressure_enabled = enabled;
    }

    pub fn show_grid(&self) -> bool {
        self.state.borrow().show_grid
    }

    /// Uses `keymap` for undo, redo, zoom and arranging the selection.
    pub fn set_keymap(&self, keymap: Keymap) {
        self.state.borrow_mut().keymap = keymap;
    }

    /// The shortcuts the canvas goes by.
    pub fn keymap(&self) -> Keymap {
        self.state.borrow().keymap.clone()
    }

    /// Whether the pages have the keyboard focus and are not taking typed
    /// text (an open text box), so a plain key can be a shortcut.
    pub fn takes_shortcut_keys(&self) -> bool {
        self.area.has_focus() && self.state.borrow().editing.is_none()
    }

    pub fn grow_pages(&self) -> bool {
        self.state.borrow().grow_pages
    }

    /// Whether a page grows (to the right and down) to take a stroke
    /// written past its edge.
    pub fn set_grow_pages(&self, grow: bool) {
        self.state.borrow_mut().grow_pages = grow;
    }

    /// Whether page `index` has room added around its background.
    pub fn page_has_margins(&self, index: usize) -> bool {
        self.state.borrow().doc.as_ref().and_then(|d| d.pages.get(index)).is_some_and(|p| !p.margins.is_zero())
    }

    /// Takes the room added around page `index` back in, as far as its
    /// content allows (one undo step).
    pub fn trim_margins(&self, index: usize) {
        self.commit_editing();
        let Some(page) = self.page_snapshot(index) else {
            return;
        };
        if page.margins.is_zero() {
            return;
        }
        let trimmed = least_margins(&page);
        if trimmed == page.margins {
            return;
        }
        self.record_change();
        if let Some(p) = self.state.borrow_mut().doc.as_mut().and_then(|d| d.pages.get_mut(index)) {
            set_margins(p, trimmed);
        }
        self.state.borrow_mut().cache.clear();
        self.update_layout();
        self.pages_rearranged();
    }

    /// The page edge (right, bottom or their corner) a press at (`x`, `y`)
    /// would grab: within `EDGE_GRAB` pixels outside it.
    fn edge_at(&self, x: f64, y: f64) -> Option<(usize, bool, bool)> {
        let st = self.state.borrow();
        let doc = st.doc.as_ref()?;
        let (z, width) = (st.zoom, self.area.width() as f64);
        // Only the page whose slot the press is in can be near enough: the
        // grab reaches less far below a page than the gap after it.
        let i = page_slot(&st.tops, y)?;
        let (page, top) = (doc.pages.get(i)?, st.tops[i]);
        let (pw, ph) = (page.width * z, page.height * z);
        let left = (width - pw) / 2.0;
        let (right, bottom) = (left + pw, top + ph);
        let near_right = x >= right && x <= right + EDGE_GRAB && y >= top && y <= bottom + EDGE_GRAB;
        let near_bottom = y >= bottom && y <= bottom + EDGE_GRAB && x >= left && x <= right + EDGE_GRAB;
        (near_right || near_bottom).then_some((i, near_right, near_bottom))
    }

    /// Starts dragging a page's edge, if (`x`, `y`) grabs one.
    fn begin_edge_drag(&self, x: f64, y: f64) -> bool {
        let Some((page, right, bottom)) = self.edge_at(x, y) else {
            return false;
        };
        let mut st = self.state.borrow_mut();
        let Some(doc) = st.doc.as_ref() else {
            return false;
        };
        let p = &doc.pages[page];
        let least = least_margins(p);
        let drag = EdgeDrag { page, right, bottom, start: p.margins, least: (least.right, least.bottom), before: doc.pages.clone() };
        st.edge_drag = Some(drag);
        st.draw_origin = (x, y);
        true
    }

    /// Follows a page-edge drag: the right edge stays under the pointer
    /// (pages are centered, so it moves half as far as the page widens).
    fn update_edge_drag(&self, offset_x: f64, offset_y: f64) {
        {
            let mut st = self.state.borrow_mut();
            let z = st.zoom;
            let State { edge_drag, doc, cache, .. } = &mut *st;
            let (Some(drag), Some(doc)) = (edge_drag.as_ref(), doc.as_mut()) else {
                return;
            };
            let mut margins = drag.start;
            if drag.right {
                margins.right = (drag.start.right + 2.0 * offset_x / z).max(drag.least.0);
            }
            if drag.bottom {
                margins.bottom = (drag.start.bottom + offset_y / z).max(drag.least.1);
            }
            if let Some(page) = doc.pages.get_mut(drag.page) {
                set_margins(page, margins);
            }
            cache.remove(&drag.page);
        }
        self.update_layout();
    }

    /// Ends a page-edge drag (one undo step, if anything changed).
    fn end_edge_drag(&self) {
        let Some(drag) = self.state.borrow_mut().edge_drag.take() else {
            return;
        };
        let changed = self.state.borrow().doc.as_ref().is_some_and(|d| d.pages != drag.before);
        if changed {
            self.state.borrow_mut().history.record(drag.before);
            self.pages_rearranged();
        }
        self.area.queue_draw();
    }

    /// Whether the snap grid is drawn over the pages. Only on screen: it is
    /// never part of thumbnails, saved files or exports.
    /// Night mode: the pages show light and dark swapped - white paper
    /// turns near-black and black ink white - while colors keep their hue,
    /// so a yellow highlight stays yellow. Only what is shown changes: the
    /// document, exports and prints stay as they are.
    ///
    /// Done by GTK on the way to the screen (a CSS filter on the drawing
    /// area, see style.rs), so with OpenGL it costs the processor nothing,
    /// and the page renders kept stay valid. The backdrop around the pages
    /// is left out of the filter: the drawing area leaves it clear and the
    /// scrolled view behind it shows it.
    pub fn set_night(&self, night: bool) {
        self.state.borrow_mut().night = night;
        if night {
            self.area.add_css_class("rl-night");
            self.root.add_css_class("rl-night-desk");
        } else {
            self.area.remove_css_class("rl-night");
            self.root.remove_css_class("rl-night-desk");
        }
        self.area.queue_draw();
    }

    pub fn night(&self) -> bool {
        self.state.borrow().night
    }

    pub fn set_show_grid(&self, show: bool) {
        self.state.borrow_mut().show_grid = show;
        self.area.queue_draw();
    }

    pub fn shape_regular(&self) -> bool {
        self.state.borrow().shape_regular
    }

    /// Whether rectangles and ellipses are drawn as squares and circles.
    pub fn set_shape_regular(&self, regular: bool) {
        self.state.borrow_mut().shape_regular = regular;
        self.area.queue_draw();
    }

    fn note_modifiers(&self, modifiers: gdk::ModifierType) {
        let mut st = self.state.borrow_mut();
        st.shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
        st.alt = modifiers.contains(gdk::ModifierType::ALT_MASK);
    }

    /// Notes the stylus pressure of `event`; devices without a pressure
    /// axis (a mouse, a touchpad) count as full pressure.
    fn note_pressure(&self, event: Option<gdk::Event>) {
        let pressure = event
            .and_then(|event| event.axis(gdk::AxisUse::Pressure))
            .filter(|p| p.is_finite())
            .map_or(1.0, |p| p.clamp(0.0, 1.0));
        self.state.borrow_mut().pressure = pressure;
    }

    /// The snap grid, if snapping applies right now (enabled, Alt not held).
    fn active_snap(&self) -> Option<SnapGrid> {
        let st = self.state.borrow();
        (st.snap.enabled && !st.alt).then_some(st.snap)
    }

    pub fn current_index(&self) -> usize {
        let st = self.state.borrow();
        let count = st.doc.as_ref().map(|d| d.pages.len()).unwrap_or(0);
        st.current.min(count.saturating_sub(1))
    }

    pub fn page_count(&self) -> usize {
        self.state.borrow().doc.as_ref().map(|d| d.pages.len()).unwrap_or(0)
    }

    /// Every page's (width, height) in points, in document order.
    pub fn page_sizes(&self) -> Vec<(f64, f64)> {
        let st = self.state.borrow();
        st.doc.as_ref().map(|d| d.pages.iter().map(|p| (p.width, p.height)).collect()).unwrap_or_default()
    }

    /// Inserts a blank page before or after the current page, and scrolls
    /// to it.
    pub fn insert_blank_page(&self, rel: Relative) {
        self.commit_editing();
        self.record_change();
        let current = self.current_index();
        let at = {
            let mut st = self.state.borrow_mut();
            let (w, h) = st
                .doc
                .as_ref()
                .and_then(|d| d.pages.get(current).or_else(|| d.pages.last()))
                .map(|p| (p.width, p.height))
                .unwrap_or(A4);
            let pattern = st.blank_pattern;
            let spacing = st.blank_pattern_spacing;
            let doc = st.doc.get_or_insert_with(Document::new);
            let at = match rel {
                _ if doc.pages.is_empty() => 0,
                Relative::Before => current,
                Relative::After => current + 1,
            };
            doc.insert_blank_page(at, w, h, Color::WHITE, pattern, spacing);
            st.cache.clear();
            at
        };
        self.update_layout();
        self.pages_rearranged();
        self.scroll_to_new_page(at);
    }

    /// Like `scroll_to_page`, for a page just added: the scroll range only
    /// takes it in with the next layout.
    fn scroll_to_new_page(&self, index: usize) {
        let gap = PAGE_GAP / 2.0 / self.zoom();
        self.set_view_position(ViewPosition { page: index, y: -gap, x: self.root.hadjustment().value() });
    }

    /// Embeds the PDF `bytes` and inserts all of its pages before or after
    /// the current page (one undo entry). Returns the index of the first
    /// inserted page.
    pub fn insert_pdf(&self, name: String, bytes: Vec<u8>, rel: Relative) -> anyhow::Result<usize> {
        let bytes: std::sync::Arc<[u8]> = bytes.into();
        self.commit_editing();
        let current = self.current_index();
        let first = {
            let mut st = self.state.borrow_mut();
            let State { doc, pdf, history, cache, .. } = &mut *st;
            let doc = doc.get_or_insert_with(Document::new);

            let known = doc.sources().position(|s| s.bytes == bytes);
            let source = match known {
                // Already embedded: reuse it (and its renderer).
                Some(known) => known,
                None => {
                    // Renderer first: a PDF that can't be opened must not
                    // end up embedded in the document.
                    match pdf.as_mut() {
                        Some(pdf) => {
                            pdf.add_source(bytes.clone())?;
                        }
                        None => *pdf = Some(PdfDocument::from_bytes(bytes.clone())?),
                    }
                    doc.add_source(PdfSource { name, bytes })
                }
            };
            let sizes = pdf.as_ref().map(|p| p.source_page_sizes(source).to_vec()).unwrap_or_default();
            if sizes.is_empty() {
                anyhow::bail!("The PDF has no pages.");
            }

            history.record(doc.pages.clone());
            let at = match rel {
                _ if doc.pages.is_empty() => 0,
                Relative::Before => current,
                Relative::After => current + 1,
            };
            doc.insert_pdf_pages(at, source, &sizes);
            cache.clear();
            at
        };
        {
            let mut st = self.state.borrow_mut();
            st.selected = None;
            st.lasso_selected = None;
        }
        self.update_layout();
        self.pages_rearranged();
        Ok(first)
    }

    /// Removes the current page.
    pub fn delete_current_page(&self) {
        self.remove_page(self.current_index());
    }

    /// Removes the page before or after the current one, if it exists.
    pub fn delete_page(&self, rel: Relative) {
        let current = self.current_index();
        let target = match rel {
            Relative::Before => current.checked_sub(1),
            Relative::After => Some(current + 1),
        };
        if let Some(index) = target {
            self.remove_page(index);
        }
    }

    /// Removes page `index`.
    pub fn remove_page(&self, index: usize) {
        self.commit_editing();
        let valid = self.state.borrow().doc.as_ref().is_some_and(|d| index < d.pages.len());
        if !valid {
            return;
        }
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(doc) = st.doc.as_mut() {
                doc.pages.remove(index);
            }
            st.selected = None;
            st.cache.clear();
        }
        self.update_layout();
        self.pages_rearranged();
    }

    /// Moves page `from` to position `to` (counted after it is taken out),
    /// as one undo step, and keeps it in view.
    pub fn move_page(&self, from: usize, to: usize) {
        let count = self.page_count();
        if from >= count || to >= count || from == to {
            return;
        }
        self.commit_editing();
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(doc) = st.doc.as_mut() {
                let page = doc.pages.remove(from);
                doc.pages.insert(to, page);
            }
            st.selected = None;
            st.lasso_selected = None;
            st.cache.clear();
        }
        self.update_layout();
        self.pages_rearranged();
        self.scroll_to_page(to);
    }

    /// Puts a copy of page `index`, annotations and all, right after it.
    pub fn duplicate_page(&self, index: usize) {
        self.commit_editing();
        let Some(mut copy) = self.page_snapshot(index) else {
            return;
        };
        copy.id = Uuid::new_v4();
        for annotation in &mut copy.annotations {
            annotation.id = Uuid::new_v4();
        }
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(doc) = st.doc.as_mut() {
                doc.pages.insert(index + 1, copy);
            }
            st.cache.clear();
        }
        self.update_layout();
        self.pages_rearranged();
        self.scroll_to_page(index + 1);
    }

    /// Turns page `index` a quarter turn, its annotations with it (boxes of
    /// text and pictures stay upright, moved with the page). A PDF page
    /// turns its PDF; a blank page keeps its ruling level.
    pub fn rotate_page(&self, index: usize, clockwise: bool) {
        if index >= self.page_count() {
            return;
        }
        self.commit_editing();
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(page) = st.doc.as_mut().and_then(|d| d.pages.get_mut(index)) {
                let (w, h) = (page.width, page.height);
                for annotation in &mut page.annotations {
                    annotation.kind = rotate_annotation(&annotation.kind, clockwise, w, h);
                }
                if let PageKind::Pdf { turns, .. } = &mut page.kind {
                    *turns = (*turns + if clockwise { 1 } else { 3 }) % 4;
                }
                (page.width, page.height) = (h, w);
                page.margins = page.margins.turned(clockwise);
            }
            st.selected = None;
            st.lasso_selected = None;
            st.cache.clear();
        }
        self.update_layout();
        self.pages_rearranged();
    }

    pub fn zoom(&self) -> f64 {
        self.state.borrow().zoom
    }

    /// The zoom as shown: during a zoom gesture, where it has got to.
    pub fn shown_zoom(&self) -> f64 {
        let st = self.state.borrow();
        st.live_zoom.map_or(st.zoom, |live| live.base * live.scale)
    }

    /// Zooms to `zoom`, keeping what is in the middle of the view there.
    pub fn set_zoom(&self, zoom: f64) {
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        self.zoom_around(zoom, hadj.page_size() / 2.0, vadj.page_size() / 2.0);
    }

    /// The zoom to come back to the document at (see `Zoom`).
    pub fn kept_zoom(&self) -> Zoom {
        let st = self.state.borrow();
        Zoom { at: st.zoom, fit: st.fit, view: st.fitted_view }
    }

    /// The zoom as shown to the user, in percent: 100 is the page in view
    /// just whole in the view, whatever its format.
    pub fn shown_percent(&self) -> f64 {
        let whole = self.zoom_to_fit(Fit::Page, self.current_index()).unwrap_or(1.0);
        self.shown_zoom() / whole * 100.0
    }

    /// Keeps this many pixels free at either side of a page fitted to the
    /// view, for what floats over the canvas there.
    pub fn set_side_room(&self, room: f64) {
        self.state.borrow_mut().side_room = room;
    }

    fn view_size(&self) -> (f64, f64) {
        (self.root.hadjustment().page_size(), self.root.vadjustment().page_size())
    }

    /// The zoom that fits page `index` to the view; `None` before the view
    /// has a size.
    fn zoom_to_fit(&self, fit: Fit, index: usize) -> Option<f64> {
        let view = self.view_size();
        let st = self.state.borrow();
        let page = st.doc.as_ref()?.pages.get(index)?;
        (view.0 >= 1.0 && view.1 >= 1.0).then(|| fitting_zoom(fit, (page.width, page.height), view, st.side_room))
    }

    /// Fits the page in view to the view, whole or in its width, until
    /// zoomed otherwise: when the view's size changes, so does the zoom.
    /// A whole page is scrolled to its place too; else the height scrolled
    /// to stays.
    pub fn set_fit(&self, fit: Fit) {
        if self.is_presenting() {
            return;
        }
        let view = self.view_size();
        let page = self.current_index();
        let Some(zoom) = self.zoom_to_fit(fit, page) else {
            // Once the view has a size (see `refit`).
            let mut st = self.state.borrow_mut();
            st.fit = Some(fit);
            st.fitted_view = (0.0, 0.0);
            return;
        };
        let spot = {
            let st = self.state.borrow();
            let pages = st.doc.as_ref().map_or(&[][..], |d| &d.pages[..]);
            match fit {
                Fit::Page => pages.get(page).map(|p| (page, p.width / 2.0, p.height / 2.0)),
                Fit::Width => {
                    let middle = (0.0, self.root.vadjustment().value() + view.1 / 2.0);
                    page_spot(pages, &st.tops, st.zoom, self.area.width() as f64, middle)
                        .and_then(|(page, _, y)| Some((page, pages.get(page)?.width / 2.0, y)))
                }
            }
        };
        self.zoom_keeping(zoom, spot, (view.0 / 2.0, view.1 / 2.0));
        let mut st = self.state.borrow_mut();
        st.fit = Some(fit);
        st.fitted_view = view;
    }

    /// Fits the page to the view again if the view's size changed since,
    /// keeping what is at its top there. Not in the middle of typing or
    /// drawing: a screen keyboard coming up makes the view smaller too.
    fn refit(&self) {
        let view = self.view_size();
        let (fit, pending) = {
            let st = self.state.borrow();
            let busy = st.presenting.is_some()
                || st.live_zoom.is_some()
                || st.editing.is_some()
                || st.crop.is_some()
                || st.draw_op.is_some()
                || st.dragging.is_some()
                || st.lasso_op.is_some();
            match st.fit {
                Some(fit) if !busy && st.fitted_view != view => (fit, st.pending_view),
                _ => return,
            }
        };
        let page = pending.map_or(self.current_index(), |p| p.page);
        let Some(zoom) = self.zoom_to_fit(fit, page) else {
            return;
        };
        let top = self.view_position();
        self.state.borrow_mut().refitting = true;
        self.zoom_keeping_top(zoom);
        {
            let mut st = self.state.borrow_mut();
            st.refitting = false;
            st.fit = Some(fit);
            st.fitted_view = view;
        }
        // Still on the way there: from the new zoom on.
        if pending.is_some() {
            self.set_view_position(ViewPosition { x: self.root.hadjustment().value(), ..top });
        }
    }

    /// Zooms to `zoom`, keeping what is at the top of the view there and
    /// the page in its middle.
    fn zoom_keeping_top(&self, zoom: f64) {
        let top = self.view_position();
        let middle = self.state.borrow().doc.as_ref().and_then(|d| d.pages.get(top.page)).map(|p| p.width / 2.0);
        self.zoom_keeping(zoom, middle.map(|x| (top.page, x, top.y)), (self.view_size().0 / 2.0, 0.0));
    }

    /// Zooms as `other` just did, the other half of a split view: around
    /// the middle, or where that was fitted to its new size, from the top
    /// as it was.
    pub fn zoom_like(&self, other: &Canvas) {
        if other.state.borrow().refitting {
            self.zoom_keeping_top(other.zoom());
        } else {
            self.set_zoom(other.zoom());
        }
    }

    /// Zooms to `zoom` keeping the content under (`x`, `y`) - a point in the
    /// visible area - where it is.
    pub fn zoom_around(&self, zoom: f64, x: f64, y: f64) {
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let point = (hadj.value() + x, vadj.value() + y);
        let spot = {
            let st = self.state.borrow();
            let pages = st.doc.as_ref().map_or(&[][..], |d| &d.pages[..]);
            page_spot(pages, &st.tops, st.zoom, self.area.width() as f64, point)
        };
        self.zoom_keeping(zoom, spot, (x, y));
    }

    /// Zooms to `zoom` and scrolls so that `spot` (a page and a point on
    /// it, in points) shows at (`x`, `y`) in the visible area - in the same
    /// frame, so nothing jumps.
    fn zoom_keeping(&self, zoom: f64, spot: Option<(usize, f64, f64)>, at: (f64, f64)) {
        let before = self.zoom();
        self.zoom_keeping_quietly(zoom, spot, at);
        if (self.zoom() - before).abs() >= f64::EPSILON {
            let current: Vec<Rc<dyn Fn()>> = self.zoom_listeners.borrow().clone();
            for f in current {
                f();
            }
        }
    }

    fn zoom_keeping_quietly(&self, zoom: f64, spot: Option<(usize, f64, f64)>, (x, y): (f64, f64)) {
        // Presenting, the page is fitted to the view.
        if self.is_presenting() {
            return;
        }
        self.commit_editing();
        let changed = {
            let mut st = self.state.borrow_mut();
            // Whoever fits the page says so afterwards.
            st.fit = None;
            let new = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
            let changed = (new - st.zoom).abs() >= f64::EPSILON;
            if changed {
                let old = st.render_zoom();
                st.zoom = new;
                st.cache.zoomed(old);
                st.refine_ready = false;
            }
            changed
        };
        if changed {
            self.update_cursor();
            self.update_layout();
        }
        let Some((page, lx, ly)) = spot else {
            self.area.queue_draw();
            return;
        };
        // The drawing area is about to take the new content size, but the
        // scroll range only follows once it is laid out: set both now.
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let (content_w, content_h, origin, zoom) = {
            let st = self.state.borrow();
            let (cw, ch) = content_size(&st);
            let area_w = cw.max(hadj.page_size());
            let pages = st.doc.as_ref().map_or(&[][..], |d| &d.pages[..]);
            (cw, ch, page_origin(pages, &st.tops, st.zoom, area_w, page), st.zoom)
        };
        let Some((px, py)) = origin else {
            return;
        };
        let (upper_w, upper_h) = (content_w.max(hadj.page_size()), content_h.max(vadj.page_size()));
        let sx = (px + lx * zoom - x).clamp(0.0, (upper_w - hadj.page_size()).max(0.0));
        let sy = (py + ly * zoom - y).clamp(0.0, (upper_h - vadj.page_size()).max(0.0));
        hadj.configure(sx, 0.0, upper_w, hadj.step_increment(), hadj.page_increment(), hadj.page_size());
        vadj.configure(sy, 0.0, upper_h, vadj.step_increment(), vadj.page_increment(), vadj.page_size());
        self.area.queue_draw();
    }

    pub fn is_presenting(&self) -> bool {
        self.state.borrow().presenting.is_some()
    }

    /// The page on show while presenting, and how many there are.
    pub fn presenting_page(&self) -> Option<(usize, usize)> {
        let st = self.state.borrow();
        let presenting = st.presenting?;
        Some((presenting.page, st.doc.as_ref().map_or(0, |d| d.pages.len())))
    }

    /// Shows the current page alone, fitted to the view and centered (the
    /// pages before and after it out of sight), until `stop_presenting`.
    /// Drawing goes on as before.
    pub fn start_presenting(&self) {
        if self.is_presenting() {
            return;
        }
        self.commit_editing();
        let page = self.current_index();
        {
            let mut st = self.state.borrow_mut();
            st.presenting = Some(Presenting { page, zoom_before: st.zoom, view: (0.0, 0.0) });
        }
        // Scrolling turns pages now (see the scroll controller): no bars.
        self.root.set_policy(gtk::PolicyType::External, gtk::PolicyType::External);
        self.fit_presentation();
        // For the keys that turn the pages.
        self.area.grab_focus();
    }

    /// Back to the pages as they were, at the zoom from before, on the
    /// page presented last.
    pub fn stop_presenting(&self) {
        let Some(presenting) = self.state.borrow_mut().presenting.take() else {
            return;
        };
        if self.laser_on() {
            self.toggle_laser();
        }
        self.root.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        self.set_layout_zoom(presenting.zoom_before);
        self.update_layout();
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let (content_w, content_h) = content_size(&self.state.borrow());
        let top = self.state.borrow().tops.get(presenting.page).copied().unwrap_or(0.0);
        // The scroll range only follows once the area is laid out: set it now.
        let upper_w = content_w.max(hadj.page_size());
        let upper_h = content_h.max(vadj.page_size());
        let sx = ((upper_w - hadj.page_size()) / 2.0).max(0.0);
        let sy = (top - PAGE_GAP / 2.0).clamp(0.0, (upper_h - vadj.page_size()).max(0.0));
        hadj.configure(sx, 0.0, upper_w, hadj.step_increment(), hadj.page_increment(), hadj.page_size());
        vadj.configure(sy, 0.0, upper_h, vadj.step_increment(), vadj.page_increment(), vadj.page_size());
        self.area.queue_draw();
    }

    /// Changes the zoom the pages are laid out at; the caller lays them out.
    fn set_layout_zoom(&self, zoom: f64) {
        let mut st = self.state.borrow_mut();
        if (zoom - st.zoom).abs() >= f64::EPSILON {
            let old = st.render_zoom();
            st.zoom = zoom;
            st.cache.zoomed(old);
            st.refine_ready = false;
        }
    }

    /// Fits the pages to the view as it is now and shows the page on show.
    fn fit_presentation(&self) {
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let view = (hadj.page_size(), vadj.page_size());
        if view.0 < 1.0 || view.1 < 1.0 {
            return;
        }
        let zoom = {
            let mut st = self.state.borrow_mut();
            let Some(presenting) = st.presenting.as_mut() else {
                return;
            };
            presenting.view = view;
            presenting_zoom(st.doc.as_ref().map_or(&[][..], |d| &d.pages[..]), view)
        };
        self.set_layout_zoom(zoom);
        self.update_cursor();
        self.update_layout();
        self.show_presented_page();
    }

    /// Scrolls the page on show into the view.
    fn show_presented_page(&self) {
        let Some(presenting) = self.state.borrow().presenting else {
            return;
        };
        let (view_w, view_h) = presenting.view;
        let (content_w, content_h) = content_size(&self.state.borrow());
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        hadj.configure(0.0, 0.0, content_w.max(view_w), hadj.step_increment(), hadj.page_increment(), view_w);
        vadj.configure(
            presenting.page as f64 * view_h,
            0.0,
            content_h.max(view_h),
            vadj.step_increment(),
            view_h,
            view_h,
        );
        self.area.queue_draw();
    }

    pub fn laser_on(&self) -> bool {
        self.state.borrow().laser.is_some()
    }

    /// Turns the laser pointer on or off; it only exists while presenting.
    pub fn toggle_laser(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.laser = match (st.laser.take(), st.presenting) {
                (None, Some(_)) => Some(Laser { at: st.pointer, ..Laser::default() }),
                _ => None,
            };
        }
        self.update_cursor();
        self.area.queue_draw();
    }

    /// Fades the laser pointer's trail away, frame by frame, until it is gone.
    fn fade_laser(&self) {
        {
            let mut st = self.state.borrow_mut();
            let Some(laser) = st.laser.as_mut() else {
                return;
            };
            if std::mem::replace(&mut laser.fading, true) {
                return;
            }
        }
        let state = self.state.clone();
        self.area.add_tick_callback(move |area, _| {
            area.queue_draw();
            let mut st = state.borrow_mut();
            let Some(laser) = st.laser.as_mut() else {
                return glib::ControlFlow::Break;
            };
            let now = std::time::Instant::now();
            let gone = laser.trail.iter().take_while(|p| p.is_none_or(|(_, at)| now - at > LASER_FADE)).count();
            laser.trail.drain(..gone);
            if laser.trail.is_empty() && laser.pressed.is_none() {
                laser.fading = false;
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// Shows page `index` (kept in range) while presenting.
    pub fn present_page(&self, index: usize) {
        {
            let mut st = self.state.borrow_mut();
            // A trail belongs to the page it was drawn on.
            if let Some(laser) = st.laser.as_mut() {
                laser.trail.clear();
            }
            let count = st.doc.as_ref().map_or(0, |d| d.pages.len());
            let Some(presenting) = st.presenting.as_mut() else {
                return;
            };
            if count == 0 {
                return;
            }
            presenting.page = index.min(count - 1);
        }
        self.commit_editing();
        self.show_presented_page();
    }

    /// Turns `by` pages on (back, if negative) while presenting.
    pub fn present_step(&self, by: isize) {
        if let Some((page, _)) = self.presenting_page() {
            self.present_page(page.saturating_add_signed(by));
        }
    }

    /// Starts a zoom gesture with the fingers (or pointer) at (`x`, `y`)
    /// in the visible area. Nothing if one is under way.
    fn begin_live_zoom(&self, x: f64, y: f64) {
        if self.state.borrow().live_zoom.is_some() || self.is_presenting() {
            return;
        }
        self.commit_editing();
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let area_w = self.area.width() as f64;
        let mut st = self.state.borrow_mut();
        st.live_zoom = Some(LiveZoom {
            base: st.zoom,
            scale: 1.0,
            anchor: (hadj.value() + x, vadj.value() + y),
            start: (x, y),
            now: (x, y),
            view: (hadj.page_size(), vadj.page_size()),
            scroll: (hadj.value(), vadj.value()),
            content: content_size(&st),
            area_w,
        });
    }

    /// The zoom gesture got to `scale` times the zoom it began at, with
    /// the fingers now at (`x`, `y`).
    fn update_live_zoom(&self, scale: f64, x: f64, y: f64) {
        {
            let mut st = self.state.borrow_mut();
            let Some(live) = st.live_zoom.as_mut() else {
                return;
            };
            live.scale = (live.base * scale).clamp(MIN_ZOOM, MAX_ZOOM) / live.base;
            live.now = (x, y);
        }
        self.area.queue_draw();
    }

    /// Ends the zoom gesture: lays the pages out at the zoom it got to,
    /// with what is under the fingers staying there.
    fn end_live_zoom(&self) {
        let Some(live) = self.state.borrow_mut().live_zoom.take() else {
            return;
        };
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let point = live.under((hadj.value() + live.now.0, vadj.value() + live.now.1));
        let spot = {
            let st = self.state.borrow();
            let pages = st.doc.as_ref().map_or(&[][..], |d| &d.pages[..]);
            page_spot(pages, &st.tops, st.zoom, self.area.width() as f64, point)
        };
        self.zoom_keeping(live.base * live.scale, spot, live.now);
    }

    /// The pointer's position in the visible area; its middle if the
    /// pointer is elsewhere.
    fn pointer_in_view(&self) -> (f64, f64) {
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        match self.state.borrow().pointer {
            Some((x, y)) => (x - hadj.value(), y - vadj.value()),
            None => (hadj.page_size() / 2.0, vadj.page_size() / 2.0),
        }
    }

    pub fn zoom_in(&self) {
        self.set_zoom(self.zoom() * ZOOM_STEP);
    }

    pub fn zoom_out(&self) {
        self.set_zoom(self.zoom() / ZOOM_STEP);
    }

    /// Size (width, height) in points of the current page.
    pub fn current_page_size(&self) -> Option<(f64, f64)> {
        let idx = self.current_index();
        let st = self.state.borrow();
        st.doc.as_ref()?.pages.get(idx).map(|p| (p.width, p.height))
    }

    /// Whether the current page is a resizable blank page (not a rendered PDF page).
    pub fn current_page_is_blank(&self) -> bool {
        let idx = self.current_index();
        let st = self.state.borrow();
        matches!(
            st.doc.as_ref().and_then(|d| d.pages.get(idx)).map(|p| &p.kind),
            Some(PageKind::Blank { .. })
        )
    }

    /// Ruling used for newly inserted blank pages.
    pub fn blank_pattern(&self) -> PagePattern {
        self.state.borrow().blank_pattern
    }

    /// Spacing (in PDF points) used for newly inserted blank pages' ruling.
    pub fn pattern_spacing(&self) -> f64 {
        self.state.borrow().blank_pattern_spacing
    }

    /// Sets the ruling for newly inserted blank pages; if the current page is
    /// itself blank, restyles it too. Earlier pages are left untouched.
    pub fn set_blank_pattern(&self, pattern: PagePattern) {
        self.update_blank_style(|p, _| *p = pattern);
    }

    /// Sets the ruling spacing for newly inserted blank pages; if the current
    /// page is itself blank, respaces it too. Earlier pages are left untouched.
    pub fn set_pattern_spacing(&self, spacing: f64) {
        self.update_blank_style(|_, s| *s = spacing.max(2.0));
    }

    /// Applies `f` to the blank-page defaults, and — if the current page is
    /// itself blank — to that page's own pattern/spacing too (one undo entry).
    fn update_blank_style(&self, f: impl FnOnce(&mut PagePattern, &mut f64)) {
        let idx = self.current_index();
        let is_blank = self.current_page_is_blank();
        if is_blank {
            self.record_change();
        }
        {
            let mut st = self.state.borrow_mut();
            let state: &mut State = &mut st;
            f(&mut state.blank_pattern, &mut state.blank_pattern_spacing);
            if is_blank {
                let (pattern, spacing) = (st.blank_pattern, st.blank_pattern_spacing);
                if let Some(page) = st.doc.as_mut().and_then(|d| d.pages.get_mut(idx))
                    && let PageKind::Blank { pattern: p, pattern_spacing: s, .. } = &mut page.kind
                {
                    *p = pattern;
                    *s = spacing;
                }
                st.cache.remove(&idx);
            }
        }
        if is_blank {
            self.update_layout();
        }
    }

    /// Applies a pattern/spacing to every blank page in the document (not just
    /// the current one), and makes it the default for future ones too. One
    /// undo entry for the whole change.
    pub fn apply_blank_style_to_all(&self, pattern: PagePattern, spacing: f64) {
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            let state: &mut State = &mut st;
            state.blank_pattern = pattern;
            state.blank_pattern_spacing = spacing;
            if let Some(doc) = state.doc.as_mut() {
                for page in doc.pages.iter_mut().filter(|p| matches!(p.kind, PageKind::Blank { .. })) {
                    if let PageKind::Blank { pattern: p, pattern_spacing: s, .. } = &mut page.kind {
                        *p = pattern;
                        *s = spacing;
                    }
                }
            }
            state.cache.clear();
        }
        self.update_layout();
    }

    /// Resizes the current page (blank pages only). One undo entry per call.
    pub fn resize_current_page(&self, width: f64, height: f64) {
        if !self.current_page_is_blank() {
            return;
        }
        let idx = self.current_index();
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(idx)) {
                p.width = width.max(MIN_PAGE);
                p.height = height.max(MIN_PAGE);
            }
            st.cache.remove(&idx);
        }
        self.update_layout();
    }

    /// Resets the current blank page to the nearest real PDF page size (the closest
    /// preceding one, else the closest following one; A4 if there is no PDF page).
    pub fn reset_current_page_size(&self) {
        if !self.current_page_is_blank() {
            return;
        }
        let idx = self.current_index();
        let (w, h) = self.nearest_pdf_page_size(idx);
        self.resize_current_page(w, h);
    }

    fn nearest_pdf_page_size(&self, idx: usize) -> (f64, f64) {
        let st = self.state.borrow();
        let Some(doc) = st.doc.as_ref() else {
            return A4;
        };
        let preceding = (0..idx).rev();
        let following = (idx + 1)..doc.pages.len();
        for i in preceding.chain(following) {
            if let PageKind::Pdf { .. } = doc.pages[i].kind {
                return (doc.pages[i].width, doc.pages[i].height);
            }
        }
        A4
    }

    /// Index of the page whose area contains the viewport's vertical center.
    fn compute_current(&self) -> usize {
        let st = self.state.borrow();
        let Some(doc) = st.doc.as_ref() else {
            return 0;
        };
        if doc.pages.is_empty() {
            return 0;
        }
        let adj = self.root.vadjustment();
        // At the very top the first page is it, also a low one with the
        // middle of the view already on the next.
        if adj.value() < 1.0 {
            return 0;
        }
        let center = adj.value() + adj.page_size() / 2.0;
        // The page whose bottom, half a gap down, is below the middle.
        page_slot(&st.tops, center + PAGE_GAP / 2.0).unwrap_or(0).min(doc.pages.len() - 1)
    }

    fn recompute_current(&self) {
        let index = self.compute_current();
        let changed = {
            let mut st = self.state.borrow_mut();
            let changed = st.current != index;
            st.current = index;
            changed
        };
        if changed {
            self.area.queue_draw();
        }
    }

    /// Widget-space point -> (page index, page-local point in points).
    fn page_hit(&self, x: f64, y: f64) -> Option<(usize, f64, f64)> {
        let st = self.state.borrow();
        let doc = st.doc.as_ref()?;
        hit_test(&doc.pages, &st.tops, st.zoom, self.area.width() as f64, x, y)
    }

    /// Widget-space point -> (page index, annotation index) if it lands on a text box.
    fn annotation_hit(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        let (page, lx, ly) = self.page_hit(x, y)?;
        let st = self.state.borrow();
        let doc = st.doc.as_ref()?;
        let index = annotation_at(doc.pages.get(page)?, &doc.layers, lx, ly)?;
        Some((page, index))
    }

    fn on_click(&self, n_press: i32, x: f64, y: f64, ctrl: bool) {
        self.area.grab_focus();
        if self.state.borrow().read_only {
            return;
        }
        // While cropping, clicks belong to the crop: a double-click keeps
        // it. (A press elsewhere already ended it in `on_drag_begin`.)
        if self.state.borrow().crop.is_some() {
            if n_press == 2 {
                self.finish_crop(true);
            }
            return;
        }
        // A double-click on a picture crops it.
        if n_press == 2
            && matches!(self.state.borrow().tool, Tool::Lasso | Tool::Select)
            && self.state.borrow().editing.is_none()
            && let Some((page, index)) = self.annotation_hit(x, y)
            && self.is_picture(page, index)
        {
            {
                let mut st = self.state.borrow_mut();
                st.lasso_start = None;
                st.lasso_press = None;
                st.drag_start = None;
            }
            self.start_crop(page, index);
            return;
        }
        if !self.state.borrow().pdf_selecting {
            self.clear_pdf_selection();
        }

        // Drawing/erasing tools act via the drag gesture, not clicks.
        if matches!(self.state.borrow().tool, Tool::Pen | Tool::Marker | Tool::Shape | Tool::Eraser) {
            return;
        }

        // Clicking inside the box being edited just moves the caret - with the
        // Lasso tool too, where a double-click (below) starts an edit.
        if let Some((page, lx, ly)) = self.page_hit(x, y)
            && self.click_in_editing(page, lx, ly)
        {
            return;
        }

        // Lasso: a plain click either selects just the one annotation under
        // it (replacing the selection), or deselects everything. Ctrl+click
        // instead toggles just that one annotation in/out of the current
        // selection, leaving the rest alone. A double-click on a text,
        // Markdown or LaTeX box opens it for editing.
        if self.state.borrow().tool == Tool::Lasso {
            self.commit_editing();
            self.state.borrow_mut().selected = None;

            if n_press == 2 && !ctrl {
                if let Some((page, index)) = self.annotation_hit(x, y) {
                    {
                        // The same press already armed a lasso drag (drag_begin
                        // runs first); it belongs to the edit now.
                        let mut st = self.state.borrow_mut();
                        st.lasso_selected = None;
                        st.lasso_start = None;
                        st.lasso_press = None;
                    }
                    self.start_edit_existing(page, index);
                    self.area.queue_draw();
                }
                return;
            }

            if ctrl {
                if let Some((page, index)) = self.annotation_hit(x, y)
                    && let Some(id) = self.annotation_id(page, index)
                {
                    self.toggle_lasso_selected(page, id);
                    self.state.borrow_mut().lasso_picked = true;
                }
                return;
            }

            // The click gesture fires on *press*, before a drag gets any
            // chance to move (and so before it's known whether this press
            // will become a group move) - so if it landed inside the current
            // multi-selection, leave that selection alone here and let the
            // drag handlers (which see the same press) decide: either they
            // turn it into a group move, or nothing moves and the selection
            // stays as it was.
            let in_selection = self.page_hit(x, y).is_some_and(|(page, lx, ly)| {
                self.lasso_handle_at(page, lx, ly).is_some() || self.point_in_lasso_selection(page, lx, ly)
            });
            if in_selection {
                return;
            }
            let hit = self.annotation_hit(x, y);
            let selected = hit.and_then(|(page, index)| self.annotation_id(page, index).map(|id| (page, vec![id])));
            let mut st = self.state.borrow_mut();
            st.lasso_picked = selected.is_some();
            st.lasso_selected = selected;
            drop(st);
            self.area.queue_draw();
            return;
        }

        // Any other click finishes an active edit.
        self.commit_editing();

        let place_kind = self.state.borrow().place_kind;
        let hit = self.annotation_hit(x, y);

        if let Some(kind) = place_kind {
            // Only boxes with text are typed into: over a shape, a stroke
            // or a picture a new one starts.
            let box_hit = self.page_hit(x, y).and_then(|(page, lx, ly)| {
                let st = self.state.borrow();
                let doc = st.doc.as_ref()?;
                Some((page, topmost_at(doc.pages.get(page)?, &doc.layers, lx, ly, holds_text)?))
            });
            if let Some((page, index)) = box_hit {
                self.start_edit_existing(page, index);
            } else if let Some((page, lx, ly)) = self.page_hit(x, y) {
                match kind {
                    TextEditKind::Text => self.start_new_text(page, lx, ly),
                    TextEditKind::Markdown => self.start_new_markdown(page, lx, ly),
                    TextEditKind::Latex => self.start_new_latex(page, lx, ly),
                }
            }
        } else if n_press == 2 {
            if let Some((page, index)) = hit {
                self.start_edit_existing(page, index);
            }
        } else {
            let selected = hit.and_then(|(page, index)| self.annotation_id(page, index).map(|id| (page, id)));
            self.set_selected(selected);
        }
    }

    fn set_selected(&self, selected: Option<(usize, Uuid)>) {
        self.state.borrow_mut().selected = selected;
        self.area.queue_draw();
    }

    fn annotation_id(&self, page: usize, index: usize) -> Option<Uuid> {
        let st = self.state.borrow();
        st.doc.as_ref()?.pages.get(page)?.annotations.get(index).map(|a| a.id)
    }

    fn delete_selected(&self) {
        let selected = self.state.borrow().selected;
        let Some((page, id)) = selected else {
            return;
        };
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                p.annotations.retain(|a| a.id != id);
            }
            st.selected = None;
            st.cache.remove(&page);
        }
        self.area.queue_draw();
    }

    /// Whether a box is being edited and (page, lx, ly) lands inside it. The caret
    /// itself is placed by the drag gesture's `drag_begin` (which fires on press,
    /// before this click handler), so this only reports the hit and must not move
    /// the caret - doing so would clear the selection anchor that `drag_begin` set.
    fn click_in_editing(&self, page: usize, lx: f64, ly: f64) -> bool {
        let st = self.state.borrow();
        let Some(ed) = st.editing.as_ref() else {
            return false;
        };
        if ed.page != page {
            return false;
        }
        let (w, h) = ed.extent();
        lx >= ed.x && lx <= ed.x + w && ly >= ed.y && ly <= ed.y + h
    }

    fn start_new_text(&self, page: usize, lx: f64, ly: f64) {
        self.start_new_edit(page, lx, ly, TextEditKind::Text);
    }

    fn start_new_markdown(&self, page: usize, lx: f64, ly: f64) {
        self.start_new_edit(page, lx, ly, TextEditKind::Markdown);
    }

    fn start_new_latex(&self, page: usize, lx: f64, ly: f64) {
        self.start_new_edit(page, lx, ly, TextEditKind::Latex);
    }

    fn start_new_edit(&self, page: usize, lx: f64, ly: f64, kind: TextEditKind) {
        let Some(layer) = self.layer_to_draw() else {
            return;
        };
        self.begin_edit_session();
        {
            let mut st = self.state.borrow_mut();
            st.selected = None;
            let size = st.text_size;
            // The I-beam cursor is centered on the click, so center the text line on
            // it too (place the box top half a line up) — the text then sits inside
            // the caret stroke instead of below it.
            let y = (ly - text_line_height(size) / 2.0).max(0.0);
            // New boxes sit on the grid (their top-left corner does).
            let page_size = st.doc.as_ref().and_then(|d| d.pages.get(page)).map(|p| (p.width, p.height));
            let (lx, y) = match (st.snap.enabled && !st.alt, page_size) {
                (true, Some(page_size)) => st.snap.point((lx, y), page_size),
                _ => (lx, y),
            };
            let wrap = TextEdit::wrap_for(kind, lx, page_size.map(|(w, _)| w));
            st.editing = Some(TextEdit {
                page,
                x: lx,
                y,
                size,
                glyphs: Vec::new(),
                cursor: 0,
                anchor: None,
                id: Uuid::new_v4(),
                index: None,
                layer,
                kind,
                wrap,
            });
        }
        self.area.queue_draw();
    }

    /// Lifts an existing annotation into the editor (removing it from the model).
    fn start_edit_existing(&self, page: usize, index: usize) {
        self.begin_edit_session();
        let removed = {
            let mut st = self.state.borrow_mut();
            remove_annotation_at(&mut st.doc, page, index)
        };
        let Some(annotation) = removed else {
            return;
        };
        let (x, y, size, glyphs, id, kind) = match &annotation.kind {
            AnnotationKind::Text(t) => (t.x, t.y, t.size, ann_glyphs(t), annotation.id, TextEditKind::Text),
            AnnotationKind::Markdown(m) => {
                (m.x, m.y, m.size, glyphs_from_plain(&m.source), annotation.id, TextEditKind::Markdown)
            }
            AnnotationKind::Latex(l) => {
                (l.x, l.y, l.size, glyphs_from_plain(&l.source), annotation.id, TextEditKind::Latex)
            }
            // Only text/Markdown/Latex boxes are editable; restore anything else and bail.
            _ => {
                let mut st = self.state.borrow_mut();
                if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                    let at = index.min(p.annotations.len());
                    p.annotations.insert(at, annotation);
                }
                return;
            }
        };
        {
            let mut st = self.state.borrow_mut();
            let cursor = glyphs.len();
            st.selected = None;
            let page_width = st.doc.as_ref().and_then(|d| d.pages.get(page)).map(|p| p.width);
            let wrap = TextEdit::wrap_for(kind, x, page_width);
            st.editing = Some(TextEdit {
                page,
                x,
                y,
                size,
                glyphs,
                cursor,
                anchor: None,
                id,
                layer: annotation.layer,
                index: Some(index),
                kind,
                wrap,
            });
            st.cache.remove(&page);
        }
        self.area.grab_focus();
        self.area.queue_draw();
    }

    /// Mutates the active edit (if any) and requests a redraw.
    /// Puts the current selection's text (if any) on the system clipboard.
    fn copy_selection_to_clipboard(&self) {
        let text = self.state.borrow().editing.as_ref().and_then(|ed| {
            ed.selection().map(|(s, e)| ed.glyphs[s..e].iter().map(|g| g.ch).collect::<String>())
        });
        if let Some(text) = text
            && !text.is_empty()
        {
            self.area.clipboard().set_text(&text);
        }
    }

    fn cut_selection_to_clipboard(&self) {
        self.copy_selection_to_clipboard();
        self.edit_mut(|ed| {
            ed.delete_selection();
        });
    }

    /// Inserts the clipboard's text at the cursor (replacing any selection),
    /// preserving embedded newlines/tabs so multi-line pastes land as actual
    /// line breaks rather than being silently stripped like other control
    /// characters. Clipboard reads are async in GTK4, so this only queues
    /// the insert - it lands once the read completes.
    fn paste_text(&self) {
        let this = self.clone();
        self.area.clipboard().read_text_async(gio::Cancellable::NONE, move |result| {
            let Ok(Some(text)) = result else {
                return;
            };
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            let style = this.typing_style();
            this.edit_mut(move |ed| {
                for ch in text.chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()) {
                    ed.insert(ch, style.clone());
                }
            });
        });
    }

    fn edit_mut(&self, f: impl FnOnce(&mut TextEdit)) {
        {
            let mut st = self.state.borrow_mut();
            let State { doc, editing, .. } = &mut *st;
            if let Some(ed) = editing.as_mut() {
                f(ed);
                // Lines typed on past the page's bottom push the box up. Not
                // a source: how high it is says nothing of what it renders to.
                if ed.kind == TextEditKind::Text
                    && let Some(page) = doc.as_ref().and_then(|d| d.pages.get(ed.page))
                {
                    let below = ed.y + ed.extent().1 - page.height;
                    ed.y -= below.min(ed.y).max(0.0);
                }
            }
        }
        self.area.queue_draw();
    }

    /// The keys to undo, redo and zoom, which also work while the pages
    /// don't have the focus.
    pub fn on_view_key(&self, keyval: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        // Undo, redo and zoom work in every mode (any active edit is
        // committed first) - on whatever keys they are set to, as long as
        // those take a modifier: a plain letter types while editing.
        let commands =
            [Command::Redo, Command::Undo, Command::ZoomIn, Command::ZoomOut, Command::WholePage, Command::FitWidth];
        let command = self.state.borrow().keymap.find(&commands, keyval, state);
        let plain_while_editing = self.state.borrow().editing.is_some()
            && !state.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK);
        if let Some(command) = command.filter(|_| !plain_while_editing) {
            match command {
                Command::Redo => self.redo(),
                Command::Undo => self.undo(),
                Command::ZoomIn => self.zoom_in(),
                Command::WholePage => self.set_fit(Fit::Page),
                Command::FitWidth => self.set_fit(Fit::Width),
                _ => self.zoom_out(),
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    fn on_key(&self, keyval: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        // While cropping: Enter keeps the crop, Escape drops it.
        if self.state.borrow().crop.is_some() {
            match keyval {
                gdk::Key::Return | gdk::Key::KP_Enter => self.finish_crop(true),
                gdk::Key::Escape => self.finish_crop(false),
                _ => return glib::Propagation::Proceed,
            }
            return glib::Propagation::Stop;
        }
        // Only to read in: zooming, and copying or letting go of picked-out text.
        if self.state.borrow().read_only {
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            let zooms = [Command::ZoomIn, Command::ZoomOut, Command::WholePage, Command::FitWidth];
            let zoom = self.state.borrow().keymap.find(&zooms, keyval, state);
            match zoom {
                Some(Command::ZoomIn) => self.zoom_in(),
                Some(Command::WholePage) => self.set_fit(Fit::Page),
                Some(Command::FitWidth) => self.set_fit(Fit::Width),
                Some(_) => self.zoom_out(),
                None if ctrl && matches!(keyval, gdk::Key::c | gdk::Key::C) => {
                    self.copy_picked_text();
                }
                None if keyval == gdk::Key::Escape => self.clear_pdf_selection(),
                None => return glib::Propagation::Proceed,
            }
            return glib::Propagation::Stop;
        }
        if self.on_view_key(keyval, state) == glib::Propagation::Stop {
            return glib::Propagation::Stop;
        }

        if self.state.borrow().editing.is_none() {
            // Not editing: the selection goes in front of or behind the rest.
            if self.selection().is_some() {
                // The arrow keys move it: a point at a time, with Shift by a
                // cell of the grid (10 points without one).
                let others = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK;
                if let Some((x, y)) = arrow(keyval)
                    && !state.intersects(others)
                {
                    let far = self.active_snap().map_or(10.0, |grid| grid.size.clamp(SnapGrid::MIN_SIZE, SnapGrid::MAX_SIZE));
                    let step = if state.contains(gdk::ModifierType::SHIFT_MASK) { far } else { 1.0 };
                    self.nudge_selection(x * step, y * step);
                    return glib::Propagation::Stop;
                }
                if self.state.borrow().keymap.matches(Command::Duplicate, keyval, state) {
                    self.duplicate_selection();
                    return glib::Propagation::Stop;
                }
                let order = self.state.borrow().keymap.find(&[Command::ToFront, Command::ToBack], keyval, state);
                if let Some(command) = order {
                    self.arrange_selection(command == Command::ToFront);
                    return glib::Propagation::Stop;
                }
            }
            // Not editing: Delete/Backspace removes the Lasso group, or else the
            // single selected box.
            if matches!(keyval, gdk::Key::Delete | gdk::Key::KP_Delete | gdk::Key::BackSpace) {
                if self.state.borrow().lasso_selected.is_some() {
                    self.delete_lasso_selected();
                    return glib::Propagation::Stop;
                }
                if self.state.borrow().selected.is_some() {
                    self.delete_selected();
                    return glib::Propagation::Stop;
                }
            }
            // Ctrl+C copies PDF text picked out with the Select tool; Escape
            // lets it go.
            if self.state.borrow().pdf_selection.is_some() {
                if state.contains(gdk::ModifierType::CONTROL_MASK) && matches!(keyval, gdk::Key::c | gdk::Key::C) {
                    self.copy_picked_text();
                    return glib::Propagation::Stop;
                }
                if keyval == gdk::Key::Escape {
                    self.clear_pdf_selection();
                    return glib::Propagation::Stop;
                }
            }
            if state.contains(gdk::ModifierType::CONTROL_MASK) {
                match keyval {
                    gdk::Key::c | gdk::Key::C if self.has_selection() => {
                        self.copy_selection();
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::x | gdk::Key::X if self.has_selection() => {
                        self.cut_selection();
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::v | gdk::Key::V => {
                        self.paste(None);
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }
            return glib::Propagation::Proceed;
        }

        let extend = state.contains(gdk::ModifierType::SHIFT_MASK);
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);

        match keyval {
            // Escape is done typing, as a click elsewhere is: the box stays
            // (rendered, for Markdown and LaTeX); undo takes it back.
            gdk::Key::Escape => self.commit_editing(),
            gdk::Key::Return | gdk::Key::KP_Enter => {
                // Text commits on Ctrl+Enter; Markdown/Latex commit (and
                // render) on Shift+Enter, since Shift'd text is otherwise
                // meaningless here.
                let renders_on_commit = self
                    .state
                    .borrow()
                    .editing
                    .as_ref()
                    .is_some_and(|ed| matches!(ed.kind, TextEditKind::Markdown | TextEditKind::Latex));
                let commits = if renders_on_commit { extend } else { ctrl };
                if commits {
                    self.commit_editing();
                } else {
                    let style = self.typing_style();
                    self.edit_mut(move |ed| ed.insert('\n', style));
                }
            }
            gdk::Key::BackSpace => self.edit_mut(TextEdit::backspace),
            gdk::Key::Delete | gdk::Key::KP_Delete => self.edit_mut(TextEdit::delete_forward),
            gdk::Key::Left | gdk::Key::KP_Left => {
                self.edit_mut(move |ed| if ctrl { ed.move_word_left(extend) } else { ed.move_left(extend) })
            }
            gdk::Key::Right | gdk::Key::KP_Right => {
                self.edit_mut(move |ed| if ctrl { ed.move_word_right(extend) } else { ed.move_right(extend) })
            }
            gdk::Key::Up | gdk::Key::KP_Up => self.edit_mut(move |ed| ed.move_up(extend)),
            gdk::Key::Down | gdk::Key::KP_Down => self.edit_mut(move |ed| ed.move_down(extend)),
            gdk::Key::Home | gdk::Key::KP_Home => self.edit_mut(move |ed| ed.move_home(extend)),
            gdk::Key::End | gdk::Key::KP_End => self.edit_mut(move |ed| ed.move_end(extend)),
            gdk::Key::a | gdk::Key::A if ctrl => self.edit_mut(TextEdit::select_all),
            gdk::Key::c | gdk::Key::C if ctrl => self.copy_selection_to_clipboard(),
            gdk::Key::x | gdk::Key::X if ctrl => self.cut_selection_to_clipboard(),
            gdk::Key::v | gdk::Key::V if ctrl => self.paste_text(),
            _ => match keyval.to_unicode() {
                Some(ch) if !ch.is_control() => {
                    let style = self.typing_style();
                    self.edit_mut(move |ed| ed.insert(ch, style));
                }
                _ => return glib::Propagation::Proceed,
            },
        }
        glib::Propagation::Stop
    }

    pub fn commit_editing(&self) {
        self.settle_drag();
        self.finish_crop(true);
        let editing = self.state.borrow_mut().editing.take();
        let Some(ed) = editing else {
            return;
        };
        {
            let mut st = self.state.borrow_mut();
            // Non-empty text is (re)added; clearing an existing box deletes it.
            if let Some(page) = st.doc.as_mut().and_then(|d| d.pages.get_mut(ed.page)) {
                ed.put_on(page);
            }
            st.cache.remove(&ed.page);
            // Record the session as one undo entry, but only if it changed the pages.
            if let Some(baseline) = st.edit_baseline.take()
                && st.doc.as_ref().is_some_and(|d| d.pages != baseline)
            {
                st.history.record(baseline);
            }
        }
        self.area.queue_draw();
    }

    /// Ends a drag that has annotations lifted off their page: they go back
    /// where they are now, before anything else is done to the document.
    fn settle_drag(&self) {
        let lifted = matches!(self.state.borrow().lasso_op, Some(LassoOp::Move { .. } | LassoOp::Scale { .. }));
        if lifted {
            self.end_lasso();
        }
        if self.state.borrow().dragging.is_some() {
            self.end_dragging();
        }
    }

    fn on_drag_begin(&self, x: f64, y: f64) {
        self.state.borrow_mut().drag_start = None;

        // Only to read in: a drag picks out PDF text, to copy.
        if self.state.borrow().read_only {
            self.begin_pdf_selection(x, y, false);
            return;
        }

        // While cropping, a press on the picture's handles or inside the
        // kept part changes the crop; one elsewhere keeps it and ends.
        if self.state.borrow().crop.is_some() {
            if !self.begin_crop_drag(x, y) {
                self.finish_crop(true);
            }
            return;
        }

        // Just past a page's right or bottom edge, a drag resizes the room
        // around it.
        if self.state.borrow().editing.is_none() && self.begin_edge_drag(x, y) {
            return;
        }

        // The highlighter started on PDF text highlights that text, line by
        // line (Alt draws freely instead).
        let tool = self.state.borrow().tool;
        let highlights = tool == Tool::Marker && !self.state.borrow().alt && self.drawing_layer().is_some();
        if highlights && self.begin_pdf_selection(x, y, true) {
            return;
        }

        // Drawing/erasing tools start their gesture here.
        if matches!(tool, Tool::Pen | Tool::Marker | Tool::Shape | Tool::Eraser) {
            self.begin_draw(tool, x, y);
            return;
        }

        if tool == Tool::Lasso && self.state.borrow().editing.is_none() {
            // In Text mode the drag picks out PDF text.
            if self.state.borrow().lasso_shape == LassoShape::Text {
                self.begin_pdf_selection(x, y, false);
                return;
            }
            self.begin_lasso(x, y);
            return;
        }

        // A drag inside the box being edited selects text. This applies whenever
        // an edit is active, not just with the Text/Markdown tools - editing can
        // also start from a Select/Lasso double-click, which never sets `place_kind`.
        if self.state.borrow().editing.is_some() {
            if let Some((page, lx, ly)) = self.page_hit(x, y) {
                let pos = {
                    let st = self.state.borrow();
                    match st.editing.as_ref() {
                        Some(ed) if ed.page == page => {
                            let (w, h) = ed.extent();
                            if lx >= ed.x && lx <= ed.x + w && ly >= ed.y && ly <= ed.y + h {
                                Some(ed.cursor_at(lx - ed.x, ly - ed.y))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                };
                if let Some(pos) = pos {
                    let mut st = self.state.borrow_mut();
                    if let Some(ed) = st.editing.as_mut() {
                        ed.cursor = pos;
                        ed.anchor = Some(pos);
                    }
                    st.text_drag = Some((x, y));
                    drop(st);
                    self.area.queue_draw();
                }
            }
            return;
        }

        if self.state.borrow().place_kind.is_some() {
            // Text/Markdown/Latex tool active but nothing is being edited yet
            // (about to place a new box on click) - there is no box to drag.
            return;
        }

        // Otherwise a drag on any annotation (text, stroke, or shape) grabs it for moving.
        if let Some((page, index)) = self.annotation_hit(x, y) {
            let id = {
                let st = self.state.borrow();
                st.doc
                    .as_ref()
                    .and_then(|d| d.pages.get(page))
                    .and_then(|p| p.annotations.get(index))
                    .map(|a| a.id)
            };
            if let Some(id) = id {
                let mut st = self.state.borrow_mut();
                st.drag_start = Some((page, index));
                st.selected = Some((page, id));
                drop(st);
                self.area.queue_draw();
            }
        }
    }

    fn on_drag_update(&self, offset_x: f64, offset_y: f64) {
        if self.state.borrow().edge_drag.is_some() {
            self.update_edge_drag(offset_x, offset_y);
            return;
        }
        if self.state.borrow().crop.as_ref().is_some_and(|op| op.drag.is_some()) {
            self.update_crop_drag(offset_x, offset_y);
            return;
        }

        // Picking out PDF text: extend it to the pointer.
        if self.state.borrow().pdf_selecting {
            let (x, y) = {
                let st = self.state.borrow();
                (st.draw_origin.0 + offset_x, st.draw_origin.1 + offset_y)
            };
            self.extend_pdf_selection(x, y);
            return;
        }

        // Drawing/erasing: the gesture owns the pointer while draw_op is active.
        if self.state.borrow().draw_op.is_some() {
            self.update_draw(offset_x, offset_y);
            return;
        }

        // Lasso: marquee-select or group-move owns the pointer while active.
        if self.state.borrow().lasso_start.is_some() || self.state.borrow().lasso_op.is_some() {
            self.update_lasso(offset_x, offset_y);
            return;
        }

        // Text drag-select: extend the selection to the current point.
        let text_drag = self.state.borrow().text_drag;
        if let Some((sx, sy)) = text_drag {
            if let Some((page, lx, ly)) = self.page_hit(sx + offset_x, sy + offset_y) {
                let mut st = self.state.borrow_mut();
                if let Some(ed) = st.editing.as_mut()
                    && ed.page == page
                {
                    let pos = ed.cursor_at(lx - ed.x, ly - ed.y);
                    ed.cursor = pos;
                }
                drop(st);
                self.area.queue_draw();
            }
            return;
        }

        let zoom = self.state.borrow().zoom;
        let should_lift = {
            let st = self.state.borrow();
            st.dragging.is_none()
                && st.drag_start.is_some()
                && offset_x * offset_x + offset_y * offset_y > DRAG_THRESHOLD_SQ
        };
        if should_lift {
            self.lift_for_drag();
        }

        let mut st = self.state.borrow_mut();
        let grid = (st.snap.enabled && !st.alt).then_some(st.snap);
        let State { doc, dragging, .. } = &mut *st;
        if let Some(ds) = dragging {
            match ds.kind {
                DragKind::Move => {
                    let (pw, ph) = doc
                        .as_ref()
                        .and_then(|d| d.pages.get(ds.page))
                        .map(|p| (p.width, p.height))
                        .unwrap_or(A4);
                    // Keep the whole box on the page so it can't slip behind it. Always
                    // translates from `orig` (the pre-drag snapshot) so repeated clamping
                    // never accumulates drift.
                    let bounds = annotation_bounds(&ds.orig);
                    let (dx, dy) = snapped_move(grid, bounds, (offset_x / zoom, offset_y / zoom), (pw, ph));
                    ds.annotation.kind = translate_annotation(&ds.orig, dx, dy);
                }
                DragKind::Resize { start, orig_dist, orig_size } => {
                    let (bx, by, _, _) = annotation_bounds(&ds.orig);
                    let (sx, sy) = start;
                    let (nx, ny) = (sx + offset_x / zoom, sy + offset_y / zoom);
                    let new_dist = ((nx - bx).powi(2) + (ny - by).powi(2)).sqrt().max(1.0);
                    let factor = new_dist / orig_dist;
                    match &ds.orig {
                        AnnotationKind::Latex(l) => {
                            let mut l = l.clone();
                            l.size = (orig_size * factor).clamp(LATEX_MIN_SIZE, LATEX_MAX_SIZE);
                            ds.annotation.kind = AnnotationKind::Latex(l);
                        }
                        AnnotationKind::Image(img) => {
                            // Uniform scale anchored at the top-left corner, so the
                            // aspect ratio can never drift.
                            let factor = factor
                                .clamp(IMAGE_MIN_SIDE / img.width.min(img.height), 20.0);
                            let mut img = img.clone();
                            img.width *= factor;
                            img.height *= factor;
                            ds.annotation.kind = AnnotationKind::Image(img);
                        }
                        _ => {}
                    }
                }
            }
            drop(st);
            self.area.queue_draw();
        }
    }

    fn lift_for_drag(&self) {
        let Some((page, index)) = self.state.borrow_mut().drag_start.take() else {
            return;
        };
        self.lift_annotation(page, index, DragKind::Move);
    }

    /// Entry point for the dedicated right-click drag gesture: starting
    /// inside a Latex box and dragging away from its top-left corner grows
    /// it, dragging back toward that corner shrinks it - from any starting
    /// point inside the box, not just a corner handle. A separate button
    /// from the plain move-drag means the two gestures never compete for the
    /// same press.
    fn on_resize_drag_begin(&self, x: f64, y: f64) {
        if self.state.borrow().read_only {
            return;
        }
        // Not while a drawing/erasing tool owns the pointer, and not while
        // editing or about to place a new box. The Lasso tool is fine: its
        // own gestures live on the primary button only.
        let tool = self.state.borrow().tool;
        if matches!(tool, Tool::Pen | Tool::Marker | Tool::Shape | Tool::Eraser) {
            return;
        }
        if self.state.borrow().editing.is_some() || self.state.borrow().place_kind.is_some() {
            return;
        }
        let Some((page, lx, ly)) = self.page_hit(x, y) else {
            return;
        };
        let hit = {
            let st = self.state.borrow();
            st.doc.as_ref().and_then(|doc| doc.pages.get(page).map(|p| (doc, p))).and_then(|(doc, p)| {
                painted(&doc.layers, &p.annotations).into_iter().rev().find_map(|(index, a)| {
                    if !layer_editable(&doc.layers, a.layer) {
                        return None;
                    }
                    // Only kinds with a meaningful uniform scale are resizable;
                    // for images the factor works on width/height directly, so
                    // `orig_size` is unused (0.0).
                    let orig_size = match &a.kind {
                        AnnotationKind::Latex(l) => l.size,
                        AnnotationKind::Image(_) => 0.0,
                        _ => return None,
                    };
                    let (bx, by, bw, bh) = annotation_bounds(&a.kind);
                    if lx < bx || lx > bx + bw || ly < by || ly > by + bh {
                        return None;
                    }
                    let orig_dist = ((lx - bx).powi(2) + (ly - by).powi(2)).sqrt().max(1.0);
                    Some((index, orig_dist, orig_size))
                })
            })
        };
        if let Some((index, orig_dist, orig_size)) = hit {
            self.begin_resize(page, index, (lx, ly), orig_dist, orig_size);
        }
    }

    fn begin_resize(&self, page: usize, index: usize, start: (f64, f64), orig_dist: f64, orig_size: f64) {
        self.lift_annotation(page, index, DragKind::Resize { start, orig_dist, orig_size });
    }

    /// Removes annotation `index` on `page` from the model into `dragging`
    /// (one undo entry for the whole gesture), so a move/resize preview can
    /// be drawn via the overlay each frame without re-baking the cached page
    /// raster.
    fn lift_annotation(&self, page: usize, index: usize, kind: DragKind) {
        let mut st = self.state.borrow_mut();
        // Snapshot before lifting so the whole gesture is one undo entry.
        let snapshot = st.doc.as_ref().map(|d| d.pages.clone());
        let removed = remove_annotation_at(&mut st.doc, page, index);
        if let Some(annotation) = removed {
            if let Some(snapshot) = snapshot {
                st.history.record(snapshot);
            }
            st.cache.remove(&page);
            st.selected = Some((page, annotation.id));
            let orig = annotation.kind.clone();
            st.dragging = Some(DragState { page, index, annotation, orig, kind });
        }
    }

    /// Records where a Lasso-tool press landed; the actual marquee/group-move
    /// gesture is only decided once the drag exceeds the threshold (see
    /// `update_lasso`), so a plain click can still fall through to `on_click`.
    fn begin_lasso(&self, x: f64, y: f64) {
        let hit = self.page_hit(x, y);
        let mut st = self.state.borrow_mut();
        st.lasso_op = None;
        st.lasso_press = Some((x, y));
        st.lasso_start = hit;
        st.lasso_picked = false;
    }

    /// Promotes a pending Lasso press into either a group move (press landed on
    /// an already-selected annotation) or a fresh marquee rectangle.
    fn start_lasso_op(&self) {
        let Some((page, lx, ly)) = self.state.borrow().lasso_start else {
            return;
        };
        // The press picked the selection: dragging on moves nothing.
        if self.state.borrow().lasso_picked {
            return;
        }
        // A press anywhere inside the current selection's combined bounding box
        // starts a group move - not just a press on one specific item's own
        // (possibly thin/small) bounds, which made moving a multi-selection
        // together nearly impossible in practice.
        if let Some(corner) = self.lasso_handle_at(page, lx, ly) {
            self.lift_lasso_group(page, Some(corner));
        } else if self.point_in_lasso_selection(page, lx, ly) {
            self.lift_lasso_group(page, None);
        } else {
            let mut st = self.state.borrow_mut();
            st.lasso_selected = None;
            st.lasso_op = Some(match st.lasso_shape {
                LassoShape::Rect | LassoShape::Text => LassoOp::Rect { page, start: (lx, ly), current: (lx, ly) },
                LassoShape::Freeform => LassoOp::Freeform { page, points: vec![(lx, ly)] },
            });
        }
    }

    /// Whether a page-local point falls within the union bounding box of the
    /// current Lasso multi-selection. Shared by `start_lasso_op` (does a press
    /// start a group move?) and `on_click` (a plain click landing here must
    /// not collapse the selection - the click gesture fires on *press*,
    /// before a drag can distinguish itself from a click, so this is the only
    /// way to tell "might become a group drag" from "picked something else").
    fn point_in_lasso_selection(&self, page: usize, lx: f64, ly: f64) -> bool {
        let st = self.state.borrow();
        let Some((bx, by, bw, bh)) = lasso_selection_bounds(&st, page) else {
            return false;
        };
        let slack = SELECTION_SLACK / st.zoom;
        lx >= bx - slack && lx <= bx + bw + slack && ly >= by - slack && ly <= by + bh + slack
    }

    /// Which corner handle (see `frame_corners`) of the selection frame on
    /// `page` a page-local point grabs, if any.
    fn lasso_handle_at(&self, page: usize, lx: f64, ly: f64) -> Option<usize> {
        let st = self.state.borrow();
        let bounds = lasso_selection_bounds(&st, page)?;
        let reach = HANDLE_REACH / st.zoom;
        frame_corners(bounds).iter().position(|&(hx, hy)| (lx - hx).abs() <= reach && (ly - hy).abs() <= reach)
    }

    /// Shows what a drag starting under the pointer would do to the
    /// selection: resize it (on a corner handle) or move it.
    fn on_hover(&self, x: f64, y: f64) {
        if self.state.borrow().read_only {
            return;
        }
        // Just past a page's right or bottom edge: it can be dragged.
        if self.state.borrow().edge_drag.is_none() && self.state.borrow().draw_op.is_none() {
            let edge = self.edge_at(x, y).map(|(_, right, bottom)| match (right, bottom) {
                (true, true) => "nwse-resize",
                (true, false) => "ew-resize",
                _ => "ns-resize",
            });
            let on_edge = edge.is_some();
            if on_edge != self.state.borrow().hover_edge {
                self.state.borrow_mut().hover_edge = on_edge;
                if on_edge {
                    self.area.set_cursor_from_name(edge);
                } else {
                    self.update_cursor();
                }
            }
            if on_edge {
                return;
            }
        }
        {
            let st = self.state.borrow();
            if st.tool != Tool::Lasso || st.lasso_op.is_some() || st.editing.is_some() {
                return;
            }
        }
        let cursor = self.page_hit(x, y).and_then(|(page, lx, ly)| match self.lasso_handle_at(page, lx, ly) {
            Some(0 | 3) => Some("nwse-resize"),
            Some(_) => Some("nesw-resize"),
            None => self.point_in_lasso_selection(page, lx, ly).then_some("move"),
        });
        self.area.set_cursor_from_name(cursor);
    }

    /// Adds `id` to the Lasso selection, or removes it if already selected
    /// (Ctrl+click). Starts a fresh single-item selection if nothing on
    /// `page` was selected yet, or the existing selection was on another page.
    fn toggle_lasso_selected(&self, page: usize, id: Uuid) {
        let mut st = self.state.borrow_mut();
        match &mut st.lasso_selected {
            Some((sel_page, ids)) if *sel_page == page => {
                if let Some(pos) = ids.iter().position(|existing| *existing == id) {
                    ids.remove(pos);
                    if ids.is_empty() {
                        st.lasso_selected = None;
                    }
                } else {
                    ids.push(id);
                }
            }
            _ => st.lasso_selected = Some((page, vec![id])),
        }
        drop(st);
        self.area.queue_draw();
    }

    /// Lifts every currently lasso-selected annotation on `page` out of the
    /// model into a `LassoOp::Move` (or, with `scale_corner`, a
    /// `LassoOp::Scale` from that corner handle), so the group can be dragged
    /// or resized as one unit.
    fn lift_lasso_group(&self, page: usize, scale_corner: Option<usize>) {
        let mut st = self.state.borrow_mut();
        let Some((sel_page, ids)) = st.lasso_selected.clone() else {
            return;
        };
        if sel_page != page {
            return;
        }
        // Snapshot before lifting so the whole move is one undo entry.
        let snapshot = st.doc.as_ref().map(|d| d.pages.clone());
        let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) else {
            return;
        };
        let mut lifted = Vec::new();
        let mut orig = Vec::new();
        let mut at = Vec::new();
        let mut index = 0;
        p.annotations.retain(|a| {
            index += 1;
            if ids.contains(&a.id) {
                at.push(index - 1);
                orig.push(a.kind.clone());
                lifted.push(a.clone());
                false
            } else {
                true
            }
        });
        if lifted.is_empty() {
            return;
        }
        if let Some(snapshot) = snapshot {
            st.history.record(snapshot);
        }
        st.cache.remove(&page);
        st.lasso_op = Some(match scale_corner {
            Some(corner) => {
                let bounds = union_bounds(&orig);
                let uniform = orig.iter().any(|kind| !matches!(kind, AnnotationKind::Stroke(_) | AnnotationKind::Shape(_)));
                LassoOp::Scale { page, orig, lifted, at, bounds, corner, uniform }
            }
            None => LassoOp::Move { page, orig, lifted, at },
        });
    }

    fn update_lasso(&self, offset_x: f64, offset_y: f64) {
        let should_start = {
            let st = self.state.borrow();
            st.lasso_op.is_none()
                && st.lasso_start.is_some()
                && offset_x * offset_x + offset_y * offset_y > DRAG_THRESHOLD_SQ
        };
        if should_start {
            self.start_lasso_op();
        }

        let Some((px, py)) = self.state.borrow().lasso_press else {
            return;
        };
        let current_hit = self.page_hit(px + offset_x, py + offset_y);
        let zoom = self.state.borrow().zoom;

        let mut st = self.state.borrow_mut();
        let keep_proportions = st.shift;
        let grid = (st.snap.enabled && !st.alt).then_some(st.snap);
        let State { doc, lasso_op, .. } = &mut *st;
        match lasso_op {
            Some(LassoOp::Scale { page, orig, lifted, bounds, corner, uniform, .. }) => {
                let (pw, ph) =
                    doc.as_ref().and_then(|d| d.pages.get(*page)).map(|p| (p.width, p.height)).unwrap_or(A4);
                let corners = frame_corners(*bounds);
                let handle = corners[*corner];
                let anchor = corners[3 - *corner];
                let mut pointer = (handle.0 + offset_x / zoom, handle.1 + offset_y / zoom);
                // The dragged corner lands on the grid; the opposite one
                // stays where it is.
                if let Some(grid) = grid {
                    pointer = grid.point(pointer, (pw, ph));
                }
                let (sx, sy) = scale_factors(handle, anchor, pointer, *uniform || keep_proportions, (pw, ph));
                for (annotation, orig_kind) in lifted.iter_mut().zip(orig.iter()) {
                    annotation.kind = scale_annotation(orig_kind, anchor, sx, sy);
                }
            }
            Some(LassoOp::Rect { page, current, .. }) => {
                if let Some((hit_page, lx, ly)) = current_hit
                    && hit_page == *page
                {
                    *current = (lx, ly);
                }
            }
            Some(LassoOp::Freeform { page, points }) => {
                if let Some((hit_page, lx, ly)) = current_hit
                    && hit_page == *page
                {
                    points.push((lx, ly));
                }
            }
            Some(LassoOp::Move { page, orig, lifted, .. }) => {
                let (pw, ph) =
                    doc.as_ref().and_then(|d| d.pages.get(*page)).map(|p| (p.width, p.height)).unwrap_or(A4);
                let bounds = union_bounds(orig);
                let (dx, dy) = snapped_move(grid, bounds, (offset_x / zoom, offset_y / zoom), (pw, ph));
                for (annotation, orig_kind) in lifted.iter_mut().zip(orig.iter()) {
                    annotation.kind = translate_annotation(orig_kind, dx, dy);
                }
            }
            None => {}
        }
        drop(st);
        self.area.queue_draw();
    }

    fn end_lasso(&self) {
        let op = {
            let mut st = self.state.borrow_mut();
            st.lasso_start = None;
            st.lasso_press = None;
            st.lasso_op.take()
        };
        match op {
            Some(LassoOp::Move { page, lifted, at, .. } | LassoOp::Scale { page, lifted, at, .. }) => {
                let mut st = self.state.borrow_mut();
                let ids: Vec<Uuid> = lifted.iter().map(|a| a.id).collect();
                if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                    put_back(&mut p.annotations, at.into_iter().zip(lifted));
                }
                st.lasso_selected = Some((page, ids));
                st.cache.remove(&page);
                drop(st);
                self.area.queue_draw();
            }
            Some(LassoOp::Rect { page, start, current }) => {
                let (x0, y0) = start;
                let (x1, y1) = current;
                let rect = (x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs());
                let mut st = self.state.borrow_mut();
                let touching = st.select_touching;
                let ids: Vec<Uuid> = st
                    .doc
                    .as_ref()
                    .and_then(|d| d.pages.get(page).map(|p| (d, p)))
                    .map(|(d, p)| {
                        p.annotations
                            .iter()
                            .filter(|a| layer_editable(&d.layers, a.layer))
                            .filter(|a| {
                                let bounds = annotation_bounds(&a.kind);
                                if touching { rects_intersect(bounds, rect) } else { rect_contains(rect, bounds) }
                            })
                            .map(|a| a.id)
                            .collect()
                    })
                    .unwrap_or_default();
                st.lasso_selected = if ids.is_empty() { None } else { Some((page, ids)) };
                drop(st);
                self.area.queue_draw();
            }
            Some(LassoOp::Freeform { page, points }) => {
                let mut st = self.state.borrow_mut();
                let touching = st.select_touching;
                let ids: Vec<Uuid> = st
                    .doc
                    .as_ref()
                    .and_then(|d| d.pages.get(page).map(|p| (d, p)))
                    .map(|(d, p)| {
                        p.annotations
                            .iter()
                            .filter(|a| layer_editable(&d.layers, a.layer))
                            .filter(|a| polygon_selects(&points, annotation_bounds(&a.kind), touching))
                            .map(|a| a.id)
                            .collect()
                    })
                    .unwrap_or_default();
                st.lasso_selected = if ids.is_empty() { None } else { Some((page, ids)) };
                drop(st);
                self.area.queue_draw();
            }
            None => {}
        }
    }

    /// Removes every lasso-selected annotation (one undo entry).
    /// The selected annotations, in the order they are drawn, and the page
    /// they are on.
    fn selected_marks(&self) -> Option<(usize, Vec<Annotation>)> {
        let (page, ids) = self.selection()?;
        let st = self.state.borrow();
        let annotations = &st.doc.as_ref()?.pages.get(page)?.annotations;
        let marks: Vec<Annotation> = annotations.iter().filter(|a| ids.contains(&a.id)).cloned().collect();
        (!marks.is_empty()).then_some((page, marks))
    }

    /// Puts the selection on the clipboard, for `paste` here, in another tab
    /// or another window; other apps get the text in it. Returns whether
    /// there was one.
    pub fn copy_selection(&self) -> bool {
        self.commit_editing();
        let Some((_, marks)) = self.selected_marks() else {
            return false;
        };
        let text = marks_text(&marks);
        let bytes = match marks_to_bytes(marks) {
            Ok(bytes) => bytes,
            Err(err) => {
                eprintln!("copying the selection failed: {err:#}");
                return false;
            }
        };
        let mut content = vec![gdk::ContentProvider::for_bytes(MARKS_MIME, &glib::Bytes::from_owned(bytes))];
        if !text.is_empty() {
            content.push(gdk::ContentProvider::for_value(&text.to_value()));
        }
        if let Err(err) = self.area.clipboard().set_content(Some(&gdk::ContentProvider::new_union(&content))) {
            eprintln!("copying the selection failed: {err}");
            return false;
        }
        true
    }

    pub fn cut_selection(&self) {
        // Nothing goes that isn't on the clipboard.
        if self.copy_selection() {
            self.delete_selection();
        }
    }

    /// Moves the selection by (`dx`, `dy`) points, as far as it stays on
    /// its page. Moves shortly after one another (a key held) are one step
    /// to undo.
    fn nudge_selection(&self, dx: f64, dy: f64) {
        let Some(selection) = self.selection() else {
            return;
        };
        let (page, ids) = &selection;
        let mut st = self.state.borrow_mut();
        let Some(p) = st.doc.as_ref().and_then(|d| d.pages.get(*page)) else {
            return;
        };
        let chosen = |a: &Annotation| ids.contains(&a.id);
        let kinds: Vec<AnnotationKind> = p.annotations.iter().filter(|a| chosen(a)).map(|a| a.kind.clone()).collect();
        if kinds.is_empty() {
            return;
        }
        let (dx, dy) = nudge(union_bounds(&kinds), (dx, dy), (p.width, p.height));
        if (dx, dy) == (0.0, 0.0) {
            return;
        }
        let snapshot = st.doc.as_ref().map(|d| d.pages.clone()).unwrap_or_default();
        let goes_on = st.nudged.as_ref().is_some_and(|(at, last)| at.elapsed() < NUDGE_PAUSE && *last == selection);
        if !goes_on {
            st.history.slide = Slide::Pressed;
        }
        st.history.record_slide(snapshot);
        if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(*page)) {
            for a in p.annotations.iter_mut().filter(|a| chosen(a)) {
                a.kind = translate_annotation(&a.kind, dx, dy);
            }
        }
        st.cache.remove(page);
        st.nudged = Some((Instant::now(), selection));
        drop(st);
        self.area.queue_draw();
    }

    /// Adds a copy of the selection a little beside it, on the same layers,
    /// and selects that. The clipboard stays as it is.
    pub fn duplicate_selection(&self) {
        self.commit_editing();
        if let Some((page, marks)) = self.selected_marks() {
            self.place_marks(marks, page, Place::Beside, true);
        }
    }

    /// Whether the clipboard holds something `paste` can put on a page.
    pub fn can_paste(&self) -> bool {
        let formats = self.area.clipboard().formats();
        formats.contain_mime_type(MARKS_MIME)
            || formats.contains_type(gdk::Texture::static_type())
            || formats.mime_types().iter().any(|mime| mime.starts_with("image/"))
    }

    /// Pastes objects copied with `copy_selection`, or else a picture: onto
    /// the page in view, objects where they were if that is in view too,
    /// or around `at` (a page and a point on it). Reading the clipboard
    /// takes a moment: they land once that is done.
    pub fn paste(&self, at: Option<(usize, f64, f64)>) {
        self.commit_editing();
        let this = self.clone();
        let clipboard = self.area.clipboard();
        if clipboard.formats().contain_mime_type(MARKS_MIME) {
            glib::spawn_future_local(async move {
                match read_marks(&clipboard).await {
                    Ok(marks) => {
                        let (page, place) = match at {
                            Some((page, x, y)) => (page, Place::Around((x, y))),
                            None => (this.current_index(), Place::InView),
                        };
                        this.place_marks(marks, page, place, false);
                    }
                    Err(err) => eprintln!("pasting failed: {err:#}"),
                }
            });
            return;
        }
        clipboard.read_texture_async(gio::Cancellable::NONE, move |result| {
            let Ok(Some(texture)) = result else {
                return;
            };
            // Clipboard images arrive as a decoded texture; PNG keeps the
            // paste lossless in the (compressed) stored bytes.
            let png = texture.save_to_png_bytes();
            if let Err(err) = this.insert_image_bytes(png.to_vec()) {
                eprintln!("clipboard image paste failed: {err:#}");
            }
        });
    }

    /// Puts copies of `marks` on `page` in front of what is there and
    /// selects them (one undo entry); on the active layer, unless each is
    /// to `keep_layers`.
    fn place_marks(&self, mut marks: Vec<Annotation>, page: usize, place: Place, keep_layers: bool) {
        if marks.is_empty() {
            return;
        }
        let layer = if keep_layers { self.drawing_layer() } else { self.layer_to_draw() };
        if layer.is_none() && !keep_layers {
            return;
        }
        let grid = self.active_snap();
        let view = self.page_part_in_view(page);
        let (dx, dy) = {
            let st = self.state.borrow();
            let Some(p) = st.doc.as_ref().and_then(|d| d.pages.get(page)) else {
                return;
            };
            let there: Vec<_> = p.annotations.iter().map(|a| annotation_bounds(&a.kind)).collect();
            let copied: Vec<_> = marks.iter().map(|a| annotation_bounds(&a.kind)).collect();
            shift_for(&copied, &there, (p.width, p.height), place, view, grid)
        };
        for mark in &mut marks {
            mark.id = Uuid::new_v4();
            mark.kind = translate_annotation(&mark.kind, dx, dy);
            if let Some(layer) = layer.filter(|_| !keep_layers) {
                mark.layer = layer;
            }
        }
        let ids = marks.iter().map(|a| a.id).collect();
        // Selected objects belong to the Select tool.
        if self.state.borrow().tool != Tool::Lasso {
            let current = self.select_listeners.borrow().clone();
            for listener in current {
                listener();
            }
        }
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                p.annotations.extend(marks);
            }
            st.selected = None;
            st.lasso_selected = Some((page, ids));
            st.cache.remove(&page);
        }
        self.area.queue_draw();
    }

    /// The part of `page` in view, as (x, y, width, height) on it in
    /// points; `None` if none of it is.
    fn page_part_in_view(&self, page: usize) -> Option<(f64, f64, f64, f64)> {
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let st = self.state.borrow();
        let pages = &st.doc.as_ref()?.pages;
        let (left, top) = page_origin(pages, &st.tops, st.zoom, self.area.width() as f64, page)?;
        let p = pages.get(page)?;
        let part = |adj: &gtk::Adjustment, origin: f64, size: f64| {
            let from = ((adj.value() - origin) / st.zoom).clamp(0.0, size);
            let to = ((adj.value() + adj.page_size() - origin) / st.zoom).clamp(0.0, size);
            (to > from).then_some((from, to - from))
        };
        let ((x, w), (y, h)) = (part(&hadj, left, p.width)?, part(&vadj, top, p.height)?);
        Some((x, y, w, h))
    }

    /// Asks for the context menu at (`x`, `y`) in the drawing area, after a
    /// right-click there: on an object outside the selection, that one is
    /// selected first.
    fn open_menu(&self, x: f64, y: f64) {
        {
            let st = self.state.borrow();
            if st.read_only || st.presenting.is_some() || st.crop.is_some() || st.editing.is_some() {
                return;
            }
        }
        let Some((page, lx, ly)) = self.page_hit(x, y) else {
            return;
        };
        self.area.grab_focus();
        if self.state.borrow().tool == Tool::Lasso && !self.point_in_lasso_selection(page, lx, ly) {
            let hit = self.annotation_hit(x, y);
            let selected = hit.and_then(|(page, index)| self.annotation_id(page, index).map(|id| (page, vec![id])));
            let mut st = self.state.borrow_mut();
            st.selected = None;
            st.lasso_selected = selected;
            drop(st);
            self.area.queue_draw();
        }
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let current = self.menu_listeners.borrow().clone();
        for listener in current {
            listener((x - hadj.value(), y - vadj.value()), (page, lx, ly));
        }
    }

    /// Runs `f` on a right-click on a page: with where that is in `root`,
    /// for a menu to open there, and the page and the point on it.
    pub fn connect_menu(&self, f: impl Fn((f64, f64), (usize, f64, f64)) + 'static) {
        self.menu_listeners.borrow_mut().push(Rc::new(f));
    }

    /// Runs `f` when the Select tool should be picked, for something just
    /// pasted to be moved.
    pub fn connect_select_wanted(&self, f: impl Fn() + 'static) {
        self.select_listeners.borrow_mut().push(Rc::new(f));
    }

    fn delete_lasso_selected(&self) {
        let Some((page, ids)) = self.state.borrow().lasso_selected.clone() else {
            return;
        };
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                p.annotations.retain(|a| !ids.contains(&a.id));
            }
            st.lasso_selected = None;
            st.cache.remove(&page);
        }
        self.area.queue_draw();
    }

    /// The current selection as (page, ids): the Lasso group if there is one,
    /// else the single box selected in plain Select mode.
    fn selection(&self) -> Option<(usize, Vec<Uuid>)> {
        let st = self.state.borrow();
        match (&st.lasso_selected, st.selected) {
            (Some((page, ids)), _) => Some((*page, ids.clone())),
            (None, Some((page, id))) => Some((page, vec![id])),
            (None, None) => None,
        }
    }

    /// How many annotations are selected right now.
    pub fn selection_count(&self) -> usize {
        self.selection().map_or(0, |(_, ids)| ids.len())
    }

    /// Deletes whatever is selected (one undo entry).
    pub fn delete_selection(&self) {
        if self.state.borrow().lasso_selected.is_some() {
            self.delete_lasso_selected();
        } else {
            self.delete_selected();
        }
    }

    /// Puts the selection in front of (`to_front`) or behind everything
    /// else on its page, keeping the selected objects' own order (one undo
    /// entry; nothing happens if they are there already).
    pub fn arrange_selection(&self, to_front: bool) {
        let Some((page, ids)) = self.selection() else {
            return;
        };
        let arranged = {
            let st = self.state.borrow();
            let Some(p) = st.doc.as_ref().and_then(|d| d.pages.get(page)) else {
                return;
            };
            let mut annotations = p.annotations.clone();
            arrange(&mut annotations, &ids, to_front);
            (annotations.iter().map(|a| a.id).ne(p.annotations.iter().map(|a| a.id))).then_some(annotations)
        };
        let Some(annotations) = arranged else {
            return;
        };
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                p.annotations = annotations;
            }
            st.cache.remove(&page);
        }
        self.area.queue_draw();
    }

    /// The fill and outline color of the selection's (first) rectangle or
    /// ellipse; `None` if it holds nothing that can be filled.
    pub fn selection_fill(&self) -> Option<(ShapeFill, Color)> {
        let (page, ids) = self.selection()?;
        let st = self.state.borrow();
        let page = st.doc.as_ref()?.pages.get(page)?;
        page.annotations.iter().filter(|a| ids.contains(&a.id)).find_map(|a| match &a.kind {
            AnnotationKind::Shape(s) if s.shape.closed() => Some((s.fill, s.color)),
            _ => None,
        })
    }

    /// How the lines of the selection's pen strokes and shapes are drawn:
    /// `None` without any, `Some(None)` if they differ.
    pub fn selection_dash(&self) -> Option<Option<LineStyle>> {
        let (page, ids) = self.selection()?;
        let st = self.state.borrow();
        let page = st.doc.as_ref()?.pages.get(page)?;
        let mut dashes = page.annotations.iter().filter(|a| ids.contains(&a.id)).filter_map(|a| line_style(&a.kind));
        let first = dashes.next()?;
        Some(dashes.all(|dash| dash == first).then_some(first))
    }

    /// Changes how the selection looks (one undo entry): strokes and shapes
    /// take color, width and (not the highlighter's) line style, rectangles
    /// and ellipses the fill, text boxes the color. Markdown, LaTeX and
    /// image boxes have none of these and are left alone.
    pub fn restyle_selection(&self, change: Restyle) {
        let Some((page, ids)) = self.selection() else {
            return;
        };
        let restyled: Vec<(Uuid, AnnotationKind)> = {
            let st = self.state.borrow();
            st.doc
                .as_ref()
                .and_then(|d| d.pages.get(page))
                .map(|p| {
                    p.annotations
                        .iter()
                        .filter(|a| ids.contains(&a.id))
                        .filter_map(|a| {
                            let kind = restyle_kind(&a.kind, change);
                            (kind != a.kind).then_some((a.id, kind))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        if restyled.is_empty() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            if let Some(snapshot) = st.doc.as_ref().map(|d| d.pages.clone()) {
                // Widths and how much a fill covers come from sliders.
                if change.width.is_some() || matches!(change.fill, Some(FillChange::Opacity(_))) {
                    st.history.record_slide(snapshot);
                } else {
                    st.history.record(snapshot);
                }
            }
            if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                for (id, kind) in restyled {
                    if let Some(annotation) = p.annotations.iter_mut().find(|a| a.id == id) {
                        annotation.kind = kind;
                    }
                }
            }
            st.cache.remove(&page);
        }
        self.area.queue_draw();
    }

    /// The text of page `index` if it is a PDF page (read once, then kept).
    pub fn page_text(&self, index: usize) -> Option<Rc<PageText>> {
        let (key, (bx, by, bw, bh), keep) = {
            let st = self.state.borrow();
            let doc = st.doc.as_ref()?;
            let page = doc.pages.get(index)?;
            // The text of the page with picked-out text stays.
            let keep = st.pdf_selection.and_then(|s| doc.pages.get(s.page)).and_then(|p| text_key(p));
            (text_key(page)?, page.background_rect(), keep)
        };
        if let Some(text) = self.state.borrow_mut().page_texts.get(&key) {
            return Some(text);
        }
        let (source, page_index, turns, ..) = key;
        let mut text = self.state.borrow().pdf.as_ref()?.page_text(source, page_index).ok()?;
        // The boxes come in the unturned PDF page's points; it sits inside
        // the page's margins.
        let unturned = if turns % 2 == 1 { (bh, bw) } else { (bw, bh) };
        for (_, b) in &mut text.chars {
            let [x1, y1, x2, y2] = b.map(f64::from);
            let p = turn_point(turns, unturned, (x1, y1));
            let q = turn_point(turns, unturned, (x2, y2));
            *b = [p.0.min(q.0) + bx, p.1.min(q.1) + by, p.0.max(q.0) + bx, p.1.max(q.1) + by].map(|v| v as f32);
        }
        let text = Rc::new(text);
        self.state.borrow_mut().page_texts.insert(key, text.clone(), keep);
        Some(text)
    }

    /// Searches the PDF text of every page for `query` (ignoring case),
    /// makes the first hit at or after the current page current, and
    /// scrolls to it. Returns (current hit, number of hits) found so far:
    /// a long document is looked through bit by bit, and the search
    /// listener hears as more is found. An empty query ends the search.
    pub fn search(&self, query: &str) -> Option<(usize, usize)> {
        if query.trim().is_empty() {
            self.clear_search();
            return None;
        }
        self.start_search(query, self.current_index(), true);
        self.search_found()
    }

    /// Starts looking through the pages for `query`, from page `from` to
    /// the end, then from the start; `reveal` scrolls to the first hit.
    fn start_search(&self, query: &str, from: usize, reveal: bool) {
        let id = {
            let mut st = self.state.borrow_mut();
            let pages = st.doc.as_ref().map_or(0, |d| d.pages.len());
            st.searches += 1;
            let id = st.searches;
            let todo: Vec<usize> = (from.min(pages)..pages).chain(0..from.min(pages)).rev().collect();
            let ink_todo = if handwriting::Model::Text.is_installed() { todo.clone() } else { Vec::new() };
            let needle = fold_query(query).into();
            st.search = Some(Search { query: query.to_string(), needle, hits: Vec::new(), current: 0, todo, ink_todo, reveal, id });
            id
        };
        self.area.queue_draw();
        self.search_on(id);
        self.search_ink();
    }

    /// Goes on with search `id` bit by bit until every page was looked
    /// through. While a page is being rendered it waits, rather than have
    /// the window wait for the render to get at the PDF's text.
    fn search_on(&self, id: u64) {
        let rendering = self.state.borrow().pdf.as_ref().is_some_and(PdfDocument::is_rendering);
        if !rendering && !self.search_some(id) {
            return;
        }
        let canvas = self.clone();
        if rendering {
            glib::timeout_add_local_once(SEARCH_SLICE, move || canvas.search_on(id));
        } else {
            glib::idle_add_local_once(move || canvas.search_on(id));
        }
    }

    /// Looks through pages for search `id` for a while (`SEARCH_SLICE`);
    /// returns whether pages are left. Stops once another search started.
    fn search_some(&self, id: u64) -> bool {
        let until = Instant::now() + SEARCH_SLICE;
        let mut reveal = false;
        let more = loop {
            let (page, needle) = {
                let mut st = self.state.borrow_mut();
                let Some(search) = st.search.as_mut().filter(|s| s.id == id) else {
                    return false;
                };
                let Some(page) = search.todo.pop() else {
                    break false;
                };
                (page, search.needle.clone())
            };
            let found = self.hits_on_page(page, &needle);
            if let Some(search) = self.state.borrow_mut().search.as_mut() {
                reveal |= search.add(page, found);
            }
            if Instant::now() >= until {
                break true;
            }
        };
        if reveal {
            self.reveal_search_hit();
        }
        self.area.queue_draw();
        self.notify_search(self.search_found());
        more
    }

    /// Looks through the handwriting for the search under way, whichever
    /// that is by then, reading it page by page in the background.
    fn search_ink(&self) {
        if std::mem::replace(&mut self.state.borrow_mut().reading_ink, true) {
            return;
        }
        let canvas = self.clone();
        glib::spawn_future_local(async move {
            let mut reader: Option<Arc<TextReader>> = None;
            while let Some((page, id, ink)) = canvas.next_ink() {
                let known = canvas.state.borrow().ink_texts.get(&id).filter(|(of, _)| same_ink(of, &ink)).map(|(_, lines)| lines.clone());
                let lines = match known {
                    Some(lines) => lines,
                    None if ink.is_empty() => Rc::default(),
                    None => {
                        let (strokes, loaded) = (ink.clone(), reader.take());
                        let read = gio::spawn_blocking(move || {
                            let reader = loaded.map_or_else(|| TextReader::load().map(Arc::new), Ok)?;
                            let lines = reader.read(&strokes)?;
                            anyhow::Ok((reader, lines))
                        });
                        let lines = match read.await.unwrap_or_else(|_| Err(anyhow::anyhow!("it stopped unexpectedly"))) {
                            Ok((loaded, lines)) => {
                                reader = Some(loaded);
                                Rc::new(lines)
                            }
                            Err(err) => {
                                eprintln!("inkpdf: reading handwriting failed: {err:#}");
                                if let Some(search) = canvas.state.borrow_mut().search.as_mut() {
                                    search.ink_todo.clear();
                                }
                                break;
                            }
                        };
                        canvas.state.borrow_mut().ink_texts.insert(id, (ink, lines.clone()));
                        lines
                    }
                };
                canvas.found_in_ink(page, id, &lines);
            }
            canvas.state.borrow_mut().reading_ink = false;
            canvas.notify_search(canvas.search_found());
        });
    }

    /// The next page to look through the handwriting of: its index, id and
    /// strokes. It stays the next one until `found_in_ink`.
    fn next_ink(&self) -> Option<(usize, Uuid, Vec<Ink>)> {
        let mut st = self.state.borrow_mut();
        let State { doc, search, .. } = &mut *st;
        let (doc, search) = (doc.as_ref()?, search.as_mut()?);
        loop {
            let index = *search.ink_todo.last()?;
            if let Some(page) = doc.pages.get(index) {
                return Some((index, page.id, handwriting_on(page, &doc.layers)));
            }
            search.ink_todo.pop();
        }
    }

    /// Adds what the search looks for in `lines`, the handwriting on page
    /// `index`, unless another page is there or looked for by now.
    fn found_in_ink(&self, index: usize, id: Uuid, lines: &[handwriting::Line]) {
        let reveal = {
            let mut st = self.state.borrow_mut();
            let State { doc, search, .. } = &mut *st;
            let is_there = doc.as_ref().and_then(|d| d.pages.get(index)).is_some_and(|p| p.id == id);
            let Some(search) = search.as_mut().filter(|s| is_there && s.ink_todo.last() == Some(&index)) else {
                return;
            };
            search.ink_todo.pop();
            let hits = lines.iter().flat_map(|line| {
                handwriting::find(&line.chars, &search.query).into_iter().map(|(first, last)| vec![line.box_of(first, last)])
            });
            let hits = hits.collect();
            search.add(index, hits)
        };
        if reveal {
            self.reveal_search_hit();
        }
        self.area.queue_draw();
        self.notify_search(self.search_found());
    }

    /// Whether there is handwriting in the document, which a search only
    /// looks through with the model for it.
    pub fn has_handwriting(&self) -> bool {
        let st = self.state.borrow();
        st.doc.as_ref().is_some_and(|doc| doc.pages.iter().any(|page| page.annotations.iter().any(|a| is_ink(a).is_some())))
    }

    /// The pen strokes among what is selected, to read a formula in them.
    pub fn selected_ink(&self) -> Option<SelectedInk> {
        let (page, marks) = self.selected_marks()?;
        let page = self.state.borrow().doc.as_ref()?.pages.get(page)?.id;
        let (ids, ink): (Vec<Uuid>, Vec<Ink>) = marks.iter().filter_map(|a| Some((a.id, is_ink(a)?.clone()))).unzip();
        (!ids.is_empty()).then_some(SelectedInk { page, ids, ink })
    }

    /// Puts the formula `latex` in place of the strokes `of`, as high or
    /// wide as they were, as one undo step. Returns `false` if they aren't
    /// all there any more.
    pub fn replace_with_formula(&self, of: &SelectedInk, latex: &str) -> bool {
        self.commit_editing();
        self.settle_drag();
        let is_of = |a: &Annotation| of.ids.contains(&a.id);
        let found = {
            let st = self.state.borrow();
            let pages = st.doc.as_ref().map_or(&[][..], |d| &d.pages);
            pages.iter().position(|p| p.id == of.page).filter(|&i| pages[i].annotations.iter().filter(|a| is_of(a)).count() == of.ids.len())
        };
        let Some(index) = found else {
            return false;
        };
        let points = || of.ink.iter().flat_map(|s| s.iter());
        let edge = |of: fn(&(f64, f64)) -> f64, pick: fn(f64, f64) -> f64| points().map(of).reduce(pick).unwrap_or(0.0);
        let (left, right) = (edge(|p| p.0, f64::min), edge(|p| p.0, f64::max));
        let (top, bottom) = (edge(|p| p.1, f64::min), edge(|p| p.1, f64::max));
        let (width, height) = measure_latex(10.0, latex);
        let size = (10.0 * ((bottom - top) / height).min((right - left) / width)).clamp(10.0, 60.0);
        let y = (top + bottom - height * size / 10.0) / 2.0;
        self.record_change();
        {
            let mut st = self.state.borrow_mut();
            let Some(page) = st.doc.as_mut().and_then(|d| d.pages.get_mut(index)) else {
                return false;
            };
            let first = page.annotations.iter().position(is_of).unwrap_or(0);
            let layer = page.annotations[first].layer;
            page.annotations.retain(|a| !is_of(a));
            let kind = AnnotationKind::Latex(LatexAnnotation { x: left, y: y.max(0.0), size, source: latex.to_string() });
            let id = Uuid::new_v4();
            page.annotations.insert(first, Annotation { id, layer, kind });
            st.selected = None;
            st.lasso_selected = (st.tool == Tool::Lasso).then(|| (index, vec![id]));
            st.cache.remove(&index);
        }
        self.area.queue_draw();
        true
    }

    /// How much of the document the search has looked through, in percent,
    /// while it is still at it.
    pub fn search_progress(&self) -> Option<usize> {
        let st = self.state.borrow();
        let search = st.search.as_ref()?;
        let left = search.todo.len().max(search.ink_todo.len());
        let pages = st.doc.as_ref()?.pages.len().max(1);
        (left > 0).then(|| 100 * pages.saturating_sub(left) / pages)
    }

    /// (current hit, number of hits) of the search, if it found any.
    fn search_found(&self) -> Option<(usize, usize)> {
        let st = self.state.borrow();
        st.search.as_ref().filter(|s| !s.hits.is_empty()).map(|s| (s.current, s.hits.len()))
    }

    /// The hits of `needle` (see `fold_query`) on page `index`: the boxes
    /// of each.
    fn hits_on_page(&self, index: usize, needle: &str) -> Vec<Vec<Rect>> {
        let key = {
            let st = self.state.borrow();
            st.doc.as_ref().and_then(|d| d.pages.get(index)).and_then(|p| text_key(p))
        };
        let Some((source, page_index, ..)) = key else {
            return Vec::new();
        };
        let known = self.state.borrow().search_texts.get(&(source, page_index)).cloned();
        let searched = match known {
            Some(searched) => searched,
            None => {
                let Some(text) = self.page_text(index) else {
                    return Vec::new();
                };
                let searched = Rc::new(SearchText::new(&text));
                self.state.borrow_mut().search_texts.insert((source, page_index), searched.clone());
                searched
            }
        };
        // The boxes are only needed where something was found.
        if searched.find(needle).next().is_none() {
            return Vec::new();
        }
        self.page_text(index).map_or_else(Vec::new, |text| hits_in(&searched, &text, needle))
    }

    /// The table of contents: the outlines of the document's PDFs, each
    /// entry leading to the document page that shows its PDF page (wherever
    /// pages were moved to). With several PDFs that have one, each comes
    /// under its PDF's name.
    pub fn contents(&self) -> Vec<ContentsEntry> {
        let (sources, names, where_shown) = {
            let st = self.state.borrow();
            let Some(doc) = st.doc.as_ref() else {
                return Vec::new();
            };
            // Where each PDF page is shown first, and where its top is on
            // that page (none when turned: its top edge is elsewhere).
            let mut where_shown: HashMap<(usize, usize), (usize, Option<f64>)> = HashMap::new();
            for (i, page) in doc.pages.iter().enumerate() {
                if let PageKind::Pdf { page_index, source, turns } = page.kind {
                    let top = (turns == 0).then_some(page.margins.top);
                    where_shown.entry((source, page_index)).or_insert((i, top));
                }
            }
            let names: Vec<String> = doc.sources().map(|s| s.name.clone()).collect();
            (st.pdf.as_ref().map_or(0, |p| p.n_sources()), names, where_shown)
        };
        let outlines: Vec<(usize, Rc<Vec<OutlineEntry>>)> = (0..sources)
            .filter_map(|source| Some((source, self.outline(source)?)))
            .filter(|(_, outline)| !outline.is_empty())
            .collect();
        let nest = outlines.len() > 1;
        let mut entries = Vec::new();
        for (source, outline) in outlines {
            if nest {
                let first = where_shown.iter().filter(|((s, _), _)| *s == source).map(|(_, &(i, _))| i).min();
                let title = names.get(source).cloned().unwrap_or_default();
                entries.push(ContentsEntry { depth: 0, title, page: first, top: None });
            }
            entries.extend(outline.iter().map(|entry| {
                let shown = entry.page.and_then(|page| where_shown.get(&(source, page)).copied());
                ContentsEntry {
                    depth: entry.depth + usize::from(nest),
                    title: entry.title.clone(),
                    page: shown.map(|(i, _)| i),
                    top: entry.top.zip(shown.and_then(|(_, top)| top)).map(|(y, top)| y + top),
                }
            }));
        }
        entries
    }

    /// The outline of PDF `source` (read once, then kept).
    fn outline(&self, source: usize) -> Option<Rc<Vec<OutlineEntry>>> {
        if let Some(outline) = self.state.borrow().outlines.get(&source) {
            return Some(outline.clone());
        }
        let outline = Rc::new(self.state.borrow().pdf.as_ref()?.outline(source).ok()?);
        self.state.borrow_mut().outlines.insert(source, outline.clone());
        Some(outline)
    }

    /// After pages moved, turned, came or went: finds the search hits again
    /// (staying near the current one, without scrolling) and lets go of
    /// picked-out PDF text, whose page may be another now.
    fn pages_rearranged(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.pdf_selection = None;
            st.layout_revision += 1;
        }
        // Looked through again from the current hit's page, without
        // scrolling.
        let current = self.current_index();
        let again = {
            let st = self.state.borrow();
            st.search.as_ref().map(|s| (s.query.clone(), s.hits.get(s.current).map_or(current, |(page, _)| *page)))
        };
        if let Some((query, from)) = again {
            self.start_search(&query, from, false);
        }
    }

    /// Lets `listener` know (current hit, number of hits) whenever the
    /// search changes or got further; `None` when nothing is found (yet, see
    /// `search_progress`) or the search ended.
    pub fn set_search_listener(&self, listener: impl Fn(Option<(usize, usize)>) + 'static) {
        self.state.borrow_mut().search_listener = Some(Rc::new(listener));
    }

    fn notify_search(&self, found: Option<(usize, usize)>) {
        let listener = self.state.borrow().search_listener.clone();
        if let Some(listener) = listener {
            listener(found);
        }
    }

    /// Moves to the next (or previous) hit, wrapping around, and scrolls to
    /// it. Returns (current hit, number of hits).
    pub fn search_step(&self, forward: bool) -> Option<(usize, usize)> {
        let found = {
            let mut st = self.state.borrow_mut();
            let search = st.search.as_mut()?;
            let n = search.hits.len();
            if n == 0 {
                return None;
            }
            search.current = if forward { (search.current + 1) % n } else { (search.current + n - 1) % n };
            (search.current, n)
        };
        self.reveal_search_hit();
        self.area.queue_draw();
        self.notify_search(Some(found));
        Some(found)
    }

    /// The current search's query, if a search is on.
    pub fn search_query(&self) -> Option<String> {
        self.state.borrow().search.as_ref().map(|s| s.query.clone())
    }

    /// Starts picking out PDF text if (`x`, `y`) is on a character of a PDF
    /// page; `highlight` for the highlighter. Returns whether it did.
    fn begin_pdf_selection(&self, x: f64, y: f64, highlight: bool) -> bool {
        let Some((page, lx, ly)) = self.page_hit(x, y) else {
            return false;
        };
        let Some(text) = self.page_text(page) else {
            return false;
        };
        let Some(at) = char_at(&text, lx, ly, true) else {
            return false;
        };
        let mut st = self.state.borrow_mut();
        st.pdf_selection = Some(PdfSelection { page, anchor: at, head: at, highlight });
        st.pdf_selecting = true;
        st.draw_origin = (x, y);
        st.selected = None;
        drop(st);
        self.area.queue_draw();
        true
    }

    /// Extends the PDF text being picked out to the character nearest
    /// (`x`, `y`) on its page.
    fn extend_pdf_selection(&self, x: f64, y: f64) {
        let Some(selection) = self.state.borrow().pdf_selection else {
            return;
        };
        let Some(text) = self.page_text(selection.page) else {
            return;
        };
        let Some((lx, ly)) = self.clamped_local(selection.page, x, y) else {
            return;
        };
        if let Some(head) = char_at(&text, lx, ly, false)
            && let Some(sel) = self.state.borrow_mut().pdf_selection.as_mut()
        {
            sel.head = head;
        }
        self.area.queue_draw();
    }

    /// Ends the drag that picks out PDF text. A highlight is made and the
    /// text let go; a plain selection stays, to copy or mark it.
    fn end_pdf_selection(&self) {
        let selection = {
            let mut st = self.state.borrow_mut();
            st.pdf_selecting = false;
            st.pdf_selection
        };
        let Some(selection) = selection else {
            return;
        };
        if selection.highlight {
            self.mark_picked_text(TextMark::Highlight);
        } else {
            self.area.queue_draw();
        }
    }

    /// Marks the PDF text picked out, with a straight stroke per line (one
    /// undo entry): the highlighter's or, for a line under it, one in the
    /// pen's color. The text is let go.
    pub fn mark_picked_text(&self, mark: TextMark) {
        let Some(selection) = self.state.borrow().pdf_selection else {
            return;
        };
        if self.layer_to_draw().is_none() {
            return;
        }
        self.clear_pdf_selection();
        let Some(text) = self.page_text(selection.page) else {
            return;
        };
        let lines = text.chars.get(selection.range()).map(text_lines).unwrap_or_default();
        if lines.is_empty() {
            return;
        }
        let (marker, pen) = {
            let st = self.state.borrow();
            (st.marker_color, st.pen_color)
        };
        self.record_change();
        for line in lines {
            let stroke = match mark {
                TextMark::Highlight => highlight_stroke(line.rect(), marker),
                TextMark::Underline => underline_stroke(&line, pen),
            };
            self.push_annotation(selection.page, AnnotationKind::Stroke(stroke));
        }
        self.area.queue_draw();
    }

    /// Where the PDF text picked out shows in the visible area (x, y,
    /// width, height), once its drag has ended; `None` if it is out of
    /// view.
    pub fn picked_text_in_view(&self) -> Option<Rect> {
        let selection = {
            let st = self.state.borrow();
            st.pdf_selection.filter(|s| !st.pdf_selecting && !s.highlight)?
        };
        let text = self.page_text(selection.page)?;
        let (x, y, w, h) = union_rects(line_boxes(text.chars.get(selection.range())?))?;
        let st = self.state.borrow();
        let z = st.zoom;
        let (left, top) = page_origin(&st.doc.as_ref()?.pages, &st.tops, z, self.area.width() as f64, selection.page)?;
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let (x, y) = (left + x * z - hadj.value(), top + y * z - vadj.value());
        let (w, h) = (w * z, h * z);
        (x < hadj.page_size() && x + w > 0.0 && y < vadj.page_size() && y + h > 0.0).then_some((x, y, w, h))
    }

    /// Copies the PDF text picked out, if any. Returns whether there was.
    pub fn copy_picked_text(&self) -> bool {
        let text = self.pdf_selection_text();
        if let Some(text) = &text {
            self.area.clipboard().set_text(text);
        }
        text.is_some()
    }

    /// The PDF text picked out with the Select tool, if any.
    fn pdf_selection_text(&self) -> Option<String> {
        let selection = self.state.borrow().pdf_selection?;
        let text = self.page_text(selection.page)?;
        let picked: String = text.chars.get(selection.range())?.iter().map(|(ch, _)| *ch).collect();
        (!picked.trim().is_empty()).then_some(picked)
    }

    pub fn clear_pdf_selection(&self) {
        if self.state.borrow_mut().pdf_selection.take().is_some() {
            self.area.queue_draw();
        }
    }

    /// The one picture selected, if exactly one picture is: its page and
    /// index.
    fn selected_picture(&self) -> Option<(usize, usize)> {
        let (page, ids) = self.selection()?;
        let [id] = ids.as_slice() else {
            return None;
        };
        let st = self.state.borrow();
        let annotations = &st.doc.as_ref()?.pages.get(page)?.annotations;
        let index = annotations.iter().position(|a| a.id == *id)?;
        matches!(annotations[index].kind, AnnotationKind::Image(_)).then_some((page, index))
    }

    /// Whether the annotation at (`page`, `index`) is a picture.
    fn is_picture(&self, page: usize, index: usize) -> bool {
        let st = self.state.borrow();
        st.doc
            .as_ref()
            .and_then(|d| d.pages.get(page))
            .and_then(|p| p.annotations.get(index))
            .is_some_and(|a| matches!(a.kind, AnnotationKind::Image(_)))
    }

    /// Whether exactly one picture is selected (so it can be cropped).
    pub fn can_crop_selection(&self) -> bool {
        self.selected_picture().is_some()
    }

    /// Starts cropping the selected picture, if exactly one is selected.
    pub fn crop_selection(&self) {
        if let Some((page, index)) = self.selected_picture() {
            self.start_crop(page, index);
        }
    }

    /// Starts cropping the picture at (`page`, `index`): it shows whole,
    /// dimmed outside the part kept, with handles to change that part;
    /// Enter or a click elsewhere keeps the crop, Escape drops it.
    fn start_crop(&self, page: usize, index: usize) {
        self.commit_editing();
        if !self.is_picture(page, index) {
            return;
        }
        let mut st = self.state.borrow_mut();
        let Some(annotation) = remove_annotation_at(&mut st.doc, page, index) else {
            return;
        };
        let AnnotationKind::Image(img) = &annotation.kind else {
            return;
        };
        let (full, keep) = (uncropped_box(img), (img.x, img.y, img.width, img.height));
        st.crop = Some(CropOp { page, index, annotation, full, keep, drag: None });
        st.selected = None;
        st.lasso_selected = None;
        st.cache.remove(&page);
        drop(st);
        self.area.queue_draw();
    }

    /// Ends cropping: with `keep`, the picture shows just the kept part
    /// (one undo step, if it changed); otherwise as it was. Either way it
    /// goes back where it was, selected.
    fn finish_crop(&self, keep: bool) {
        let Some(op) = self.state.borrow_mut().crop.take() else {
            return;
        };
        let CropOp { page, index, annotation, full, keep: kept, .. } = op;
        let id = annotation.id;
        let cropped = match &annotation.kind {
            AnnotationKind::Image(img) if keep => {
                let cropped = cropped_picture(img, full, kept);
                (cropped != *img).then_some(cropped)
            }
            _ => None,
        };
        let put_back = |canvas: &Self, annotation: Annotation| {
            let mut st = canvas.state.borrow_mut();
            if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
                let at = index.min(p.annotations.len());
                p.annotations.insert(at, annotation);
            }
        };
        put_back(self, annotation);
        if let Some(cropped) = cropped {
            // The undo step holds the picture as it was.
            self.record_change();
            let mut st = self.state.borrow_mut();
            if let Some(a) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)).and_then(|p| p.annotations.iter_mut().find(|a| a.id == id)) {
                a.kind = AnnotationKind::Image(cropped);
            }
        }
        {
            let mut st = self.state.borrow_mut();
            st.cache.remove(&page);
            if st.tool == Tool::Lasso {
                st.lasso_selected = Some((page, vec![id]));
            } else {
                st.selected = Some((page, id));
            }
        }
        self.area.queue_draw();
    }

    /// While cropping: starts a drag on a handle or inside the kept box.
    /// Returns false for a press elsewhere.
    fn begin_crop_drag(&self, x: f64, y: f64) -> bool {
        let Some((page, lx, ly)) = self.page_hit(x, y) else {
            return false;
        };
        let mut st = self.state.borrow_mut();
        let reach = HANDLE_REACH / st.zoom;
        let Some(op) = st.crop.as_mut().filter(|op| op.page == page) else {
            return false;
        };
        let (kx, ky, kw, kh) = op.keep;
        let what = crop_handles(op.keep)
            .iter()
            .position(|&(hx, hy)| (lx - hx).abs() <= reach && (ly - hy).abs() <= reach)
            .or_else(|| (lx >= kx && lx <= kx + kw && ly >= ky && ly <= ky + kh).then_some(CROP_MOVE));
        let Some(what) = what else {
            return false;
        };
        op.drag = Some((what, op.keep));
        st.draw_origin = (x, y);
        true
    }

    /// While cropping: follows a drag that began with `begin_crop_drag`.
    fn update_crop_drag(&self, offset_x: f64, offset_y: f64) {
        let mut st = self.state.borrow_mut();
        let z = st.zoom;
        if let Some(op) = st.crop.as_mut()
            && let Some((what, start)) = op.drag
        {
            op.keep = dragged_crop(what, start, op.full, offset_x / z, offset_y / z);
        }
        drop(st);
        self.area.queue_draw();
    }

    /// Gives the keyboard focus to the pages.
    pub fn focus(&self) {
        self.area.grab_focus();
    }

    pub fn clear_search(&self) {
        self.state.borrow_mut().search = None;
        self.area.queue_draw();
        self.notify_search(None);
    }

    /// Scrolls the current search hit into view, a third of the way down.
    fn reveal_search_hit(&self) {
        if self.is_presenting() {
            // Pages show whole then, one at a time.
            let page = self.state.borrow().search.as_ref().and_then(|s| s.hits.get(s.current)).map(|hit| hit.0);
            if let Some(page) = page {
                self.present_page(page);
            }
            return;
        }
        let target = {
            let st = self.state.borrow();
            let (Some(doc), Some(search)) = (st.doc.as_ref(), st.search.as_ref()) else {
                return;
            };
            let Some((page, rects)) = search.hits.get(search.current) else {
                return;
            };
            let Some(&top) = st.tops.get(*page).filter(|_| *page < doc.pages.len()) else {
                return;
            };
            let y = rects.first().map_or(0.0, |r| r.1);
            top + y * st.zoom
        };
        let vadj = self.root.vadjustment();
        let (value, view) = (vadj.value(), vadj.page_size());
        if target < value + view * 0.1 || target > value + view * 0.8 {
            vadj.set_value(target - view / 3.0);
        }
    }

    /// Where the view is scrolled to, in terms of the document: see
    /// `ViewPosition`.
    pub fn view_position(&self) -> ViewPosition {
        let st = self.state.borrow();
        if let Some(view) = st.pending_view {
            return view;
        }
        let value = self.root.vadjustment().value();
        let count = st.doc.as_ref().map_or(0, |d| d.pages.len());
        let page = st.tops.iter().take(count).rposition(|&top| top <= value).unwrap_or(0);
        let top = st.tops.get(page).copied().unwrap_or(0.0);
        let zoom = if st.zoom > 0.0 { st.zoom } else { 1.0 };
        ViewPosition { page, y: (value - top) / zoom, x: self.root.hadjustment().value() }
    }

    /// Scrolls back to `view` (from `view_position`). The scroll range
    /// only grows with the next layout pass, so for a document just shown
    /// this tries again shortly, unless the view was scrolled meanwhile.
    pub fn set_view_position(&self, mut view: ViewPosition) {
        // Pages fitted to the view are in its middle; where they were to
        // the side when the view was another size doesn't count.
        if self.state.borrow().fit.is_some() {
            view.x = ((content_size(&self.state.borrow()).0 - self.view_size().0) / 2.0).max(0.0);
        }
        let target = {
            let st = self.state.borrow();
            let count = st.doc.as_ref().map_or(0, |d| d.pages.len());
            if count == 0 {
                return;
            }
            st.tops.get(view.page.min(count - 1)).map_or(0.0, |&top| top + view.y * st.zoom)
        };
        let (hadj, vadj) = (self.root.hadjustment(), self.root.vadjustment());
        let apply = move || {
            vadj.set_value(target);
            hadj.set_value(view.x);
            (vadj.value(), hadj.value())
        };
        let got = Rc::new(Cell::new(apply()));
        let reached = move |now: (f64, f64)| (now.0 - target).abs() < 0.5 && (now.1 - view.x).abs() < 0.5;
        if reached(got.get()) {
            return;
        }
        self.state.borrow_mut().pending_view = Some(view);
        let epoch = self.state.borrow().doc_epoch;
        for (n, delay) in [0, 60, 200].into_iter().enumerate() {
            let (got, apply, root, state) = (got.clone(), apply.clone(), self.root.clone(), self.state.clone());
            glib::timeout_add_local_once(std::time::Duration::from_millis(delay), move || {
                if state.borrow().doc_epoch != epoch || state.borrow().pending_view != Some(view) {
                    return;
                }
                let now = (root.vadjustment().value(), root.hadjustment().value());
                // Scrolled meanwhile: that's where it is now.
                let moved = now != got.get();
                if !moved && !reached(now) {
                    got.set(apply());
                }
                if moved || reached(got.get()) || n == 2 {
                    state.borrow_mut().pending_view = None;
                }
            });
        }
    }

    /// Scrolls so that page `index` sits at the top of the viewport.
    pub fn scroll_to_page(&self, index: usize) {
        let top = {
            let st = self.state.borrow();
            let Some(doc) = st.doc.as_ref() else {
                return;
            };
            match st.tops.get(index.min(doc.pages.len())) {
                Some(&top) => top,
                None => return,
            }
        };
        // Half a gap of backdrop stays visible above the page.
        self.root.vadjustment().set_value(top - PAGE_GAP / 2.0);
    }

    /// Scrolls so that the point `y` points down page `index` sits near the
    /// top of the viewport.
    pub fn scroll_to_page_point(&self, index: usize, y: f64) {
        let top = {
            let st = self.state.borrow();
            let Some(doc) = st.doc.as_ref() else {
                return;
            };
            match st.tops.get(index.min(doc.pages.len())) {
                Some(&top) => top + y * st.zoom,
                None => return,
            }
        };
        self.root.vadjustment().set_value(top - PAGE_GAP);
    }

    /// Copy of page `index` as it is right now (for change detection).
    pub fn page_snapshot(&self, index: usize) -> Option<SharedPage> {
        self.state.borrow().doc.as_ref()?.pages.get(index).cloned()
    }

    /// Whether page `index` still equals `page`.
    pub fn page_matches(&self, index: usize, page: &SharedPage) -> bool {
        self.state.borrow().doc.as_ref().and_then(|d| d.pages.get(index)) == Some(page)
    }

    /// Like `render_page_thumbnail`, but with the PDF page rendered in the
    /// background: comes with the page as it was drawn. `None` if there
    /// is no such page.
    pub fn render_page_thumbnail_later(
        &self,
        index: usize,
        width: i32,
    ) -> impl std::future::Future<Output = Option<(SharedPage, cairo::ImageSurface)>> + use<> {
        let request = {
            let st = self.state.borrow();
            st.doc.as_ref().and_then(|d| d.pages.get(index)).filter(|page| width > 0 && page.width > 0.0).map(|page| {
                let zoom = width as f64 / page.width;
                let height = (page.height * zoom).ceil() as i32;
                let raster = background_raster(page, zoom, width, height).zip(st.pdf.as_ref()).map(
                    |((source, pdf_page, size), pdf)| {
                        pdf.render_later(source, pdf_page, size, zoom, Urgency::Soon, RenderTicket::default())
                    },
                );
                (zoom, height, BackgroundKey::of(page, width, height), raster)
            })
        };
        let canvas = self.clone();
        async move {
            let (zoom, height, key, raster) = request?;
            let raster = match raster {
                Some(raster) => raster.await.and_then(Result::ok).and_then(|r| r.into_surface().ok()),
                None => None,
            };
            let st = canvas.state.borrow();
            let doc = st.doc.as_ref()?;
            let page = doc.pages.get(index)?;
            if BackgroundKey::of(page, width, height) == key {
                let surface = with_annotations(&compose_background(page, zoom, width, height, raster)?, page, &doc.layers, zoom)?;
                return Some((page.clone(), surface));
            }
            // The page changed under the render (turned, resized): drawn
            // as it is now, at once.
            let page = page.clone();
            drop(st);
            Some((page, canvas.render_page_thumbnail(index, width)?))
        }
    }

    /// Renders page `index` (background plus annotations) `width` pixels wide,
    /// outside the canvas's own raster cache. PDF pages go through the
    /// sandboxed render worker like on the canvas itself.
    pub fn render_page_thumbnail(&self, index: usize, width: i32) -> Option<cairo::ImageSurface> {
        let st = self.state.borrow();
        let page = st.doc.as_ref()?.pages.get(index)?;
        if width <= 0 || page.width <= 0.0 {
            return None;
        }
        let zoom = width as f64 / page.width;
        let height = (page.height * zoom).ceil() as i32;
        let mut scratch = PageCache::default();
        page_surface(st.pdf.as_ref(), &mut scratch, index, page, &st.doc.as_ref()?.layers, zoom, width, height)
    }

    /// Which shape a new Lasso-tool drag builds (rectangle marquee or freeform).
    pub fn lasso_shape(&self) -> LassoShape {
        self.state.borrow().lasso_shape
    }

    pub fn set_lasso_shape(&self, shape: LassoShape) {
        self.state.borrow_mut().lasso_shape = shape;
    }


    fn on_drag_end(&self) {
        if self.state.borrow().edge_drag.is_some() {
            self.end_edge_drag();
            return;
        }
        if let Some(op) = self.state.borrow_mut().crop.as_mut() {
            op.drag = None;
            return;
        }
        if self.state.borrow().pdf_selecting {
            self.end_pdf_selection();
            return;
        }
        if self.state.borrow().draw_op.is_some() {
            self.finish_draw();
            return;
        }

        if self.state.borrow().lasso_start.is_some() || self.state.borrow().lasso_op.is_some() {
            self.end_lasso();
            return;
        }

        let was_text_drag = self.state.borrow_mut().text_drag.take().is_some();
        if was_text_drag {
            self.state.borrow_mut().drag_start = None;
            return;
        }
        self.end_dragging();
    }

    /// Puts the annotation being dragged or resized, if one is, back on its
    /// page.
    fn end_dragging(&self) {
        let dragging = {
            let mut st = self.state.borrow_mut();
            st.drag_start = None;
            st.dragging.take()
        };
        if let Some(ds) = dragging {
            let page_index = ds.page;
            let id = ds.annotation.id;
            let mut st = self.state.borrow_mut();
            if let Some(page) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page_index)) {
                put_back(&mut page.annotations, [(ds.index, ds.annotation)]);
            }
            // The Lasso tool tracks its selection as a group, even of one.
            if st.tool == Tool::Lasso {
                st.selected = None;
                st.lasso_selected = Some((page_index, vec![id]));
            } else {
                st.selected = Some((page_index, id));
            }
            st.cache.remove(&page_index);
            drop(st);
            self.area.queue_draw();
        }
    }

    /// Width/height in points of a page.
    fn page_size(&self, page: usize) -> Option<(f64, f64)> {
        let st = self.state.borrow();
        st.doc.as_ref()?.pages.get(page).map(|p| (p.width, p.height))
    }

    /// Maps a widget-space point to page-local points for a specific page (unclamped).
    fn page_local(&self, page: usize, wx: f64, wy: f64) -> Option<(f64, f64)> {
        let st = self.state.borrow();
        let doc = st.doc.as_ref()?;
        let z = st.zoom;
        let (left, top) = page_origin(&doc.pages, &st.tops, z, self.area.width() as f64, page)?;
        Some(((wx - left) / z, (wy - top) / z))
    }

    /// Starts a pen/shape/erase gesture at the pressed point.
    fn begin_draw(&self, tool: Tool, x: f64, y: f64) {
        let Some((page, lx, ly)) = self.page_hit(x, y) else {
            return;
        };
        // Nothing is drawn on a hidden or locked layer (the eraser works
        // across the layers it may change).
        if tool != Tool::Eraser && self.layer_to_draw().is_none() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            st.draw_origin = (x, y);
            st.selected = None;
            let op = match tool {
                Tool::Pen | Tool::Marker => {
                    let (color, width) = if tool == Tool::Marker {
                        (st.marker_color, st.marker_width)
                    } else {
                        (st.pen_color, st.pen_width)
                    };
                    let marker = tool == Tool::Marker;
                    // The highlighter is always solid.
                    let dash = if marker { LineStyle::Solid } else { st.pen_dash };
                    // The highlighter keeps an even width.
                    let pressured = st.pressure_enabled && !marker;
                    let mut model = Box::new(PenModel::new((lx, ly)));
                    let fed = model.feed(ModelerInputEventType::Down, (lx, ly), 0.0, st.pressure);
                    let (points, pressures) = fed.into_iter().unzip();
                    Draw::Stroke {
                        page,
                        points,
                        pressures,
                        pressured,
                        color,
                        width,
                        model,
                        marker,
                        dash,
                        hold: Hold::new((x, y), 0, (lx, ly)),
                    }
                }
                Tool::Shape => {
                    // A shape starts on the grid; where it ends is free, so
                    // its size is whatever was dragged.
                    let page_size = st.doc.as_ref().and_then(|d| d.pages.get(page)).map(|p| (p.width, p.height));
                    let start = match (st.snap.enabled && !st.alt, page_size) {
                        (true, Some(page_size)) => st.snap.point((lx, ly), page_size),
                        _ => (lx, ly),
                    };
                    Draw::Shape {
                        page,
                        shape: st.shape_kind,
                        origin: (lx, ly),
                        start,
                        end: start,
                        color: st.shape_color,
                        width: st.shape_width,
                        fill: st.shape_fill,
                        dash: st.shape_dash,
                        moved: false,
                    }
                }
                _ => Draw::Erase {
                    baseline: st.doc.as_ref().map(|d| d.pages.clone()).unwrap_or_default(),
                    changed: false,
                },
            };
            st.draw_op = Some(op);
        }
        if tool == Tool::Eraser {
            self.erase_at(page, lx, ly);
        }
        if matches!(tool, Tool::Pen | Tool::Marker) && self.state.borrow().hold_shapes {
            self.watch_hold();
        }
        self.area.queue_draw();
    }

    /// Watches the stroke being drawn until it ends: once the pen has
    /// rested at its end for `HOLD_DELAY`, the stroke is shown as the
    /// shape it looks like, if any (Alt keeps it as drawn).
    fn watch_hold(&self) {
        if let Some(old) = self.state.borrow_mut().hold_tick.take() {
            old.remove();
        }
        let this = self.clone();
        let tick = glib::timeout_add_local(HOLD_TICK, move || {
            let mut st = this.state.borrow_mut();
            let State { doc, draw_op, snap, alt, hold_tick, .. } = &mut *st;
            let Some(Draw::Stroke { page, points, color, width, marker, dash, hold, .. }) = draw_op.as_mut() else {
                // Ended; the source goes away with this return.
                *hold_tick = None;
                return glib::ControlFlow::Break;
            };
            if hold.tried || hold.since.elapsed() < HOLD_DELAY {
                return glib::ControlFlow::Continue;
            }
            hold.tried = true;
            let Some(page_size) = doc.as_ref().and_then(|d| d.pages.get(*page)).map(|p| (p.width, p.height)) else {
                return glib::ControlFlow::Continue;
            };
            if !*alt {
                // Like straightened lines, highlighter shapes stay off the grid.
                let grid = (snap.enabled && !*marker).then_some(*snap);
                let mut drawn = points[..hold.drawn.min(points.len())].to_vec();
                drawn.push(hold.rest);
                hold.shape = recognize_shape(&drawn, grid, page_size, *color, *width)
                    .map(|shape| ShapeAnnotation { dash: *dash, ..shape });
                if hold.shape.is_some() {
                    drop(st);
                    this.area.queue_draw();
                }
            }
            glib::ControlFlow::Continue
        });
        self.state.borrow_mut().hold_tick = Some(tick);
    }

    /// Extends the active pen/shape/erase gesture to the current point.
    fn update_draw(&self, offset_x: f64, offset_y: f64) {
        let (wx, wy) = {
            let st = self.state.borrow();
            (st.draw_origin.0 + offset_x, st.draw_origin.1 + offset_y)
        };
        enum Act {
            Stroke(usize),
            Shape(usize),
            Erase,
        }
        let act = match &self.state.borrow().draw_op {
            Some(Draw::Stroke { page, .. }) => Act::Stroke(*page),
            Some(Draw::Shape { page, .. }) => Act::Shape(*page),
            Some(Draw::Erase { .. }) => Act::Erase,
            None => return,
        };
        match act {
            Act::Stroke(page) => {
                let pressure = self.state.borrow().pressure;
                if let Some((lx, ly)) = self.stroke_local(page, wx, wy)
                    && let Some(Draw::Stroke { points, pressures, model, hold, .. }) =
                        self.state.borrow_mut().draw_op.as_mut()
                {
                    let raw = model.started.elapsed().as_secs_f64();
                    let time = model.cap_time(raw);
                    // The modeler requires strictly increasing timestamps.
                    if time > model.last_time {
                        for (point, p) in model.feed(ModelerInputEventType::Move, (lx, ly), time, pressure) {
                            points.push(point);
                            pressures.push(p);
                        }
                        model.refresh_prediction();
                    }
                    // Moving on ends a rest. A shape, once made, stays: the
                    // pen drifting as it is lifted must not undo it.
                    if hold.shape.is_none() && (wx - hold.anchor.0).hypot(wy - hold.anchor.1) > HOLD_RADIUS {
                        *hold = Hold::new((wx, wy), points.len(), (lx, ly));
                    }
                }
            }
            Act::Shape(page) => {
                if let Some(pointer) = self.clamped_local(page, wx, wy)
                    && let Some(page_size) = self.page_size(page)
                {
                    let mut st = self.state.borrow_mut();
                    let rule = ShapeRule {
                        equal_sides: st.shape_regular || st.shift,
                        angle_steps: st.shift,
                        axis_lock: (st.snap.enabled && !st.alt).then(|| st.snap.size.clamp(6.0, 12.0)),
                    };
                    let slop = TAP_SLOP / st.zoom.max(0.01);
                    if let Some(Draw::Shape { shape, origin, start, end, moved, .. }) = st.draw_op.as_mut() {
                        *end = constrain_shape_end(*shape, *origin, *start, pointer, rule, page_size);
                        *moved |= (pointer.0 - origin.0).hypot(pointer.1 - origin.1) > slop;
                    }
                }
            }
            Act::Erase => {
                if let Some((page, lx, ly)) = self.page_hit(wx, wy) {
                    self.erase_at(page, lx, ly);
                }
            }
        }
        self.area.queue_draw();
    }

    /// Page-local point clamped to the page bounds (so drawing can't leave the page).
    fn clamped_local(&self, page: usize, wx: f64, wy: f64) -> Option<(f64, f64)> {
        let (lx, ly) = self.page_local(page, wx, wy)?;
        let (pw, ph) = self.page_size(page)?;
        Some((lx.clamp(0.0, pw), ly.clamp(0.0, ph)))
    }

    /// Where a stroke on `page` goes at widget point (`wx`, `wy`): kept on
    /// the page, except that with growing pages on it may run a way past
    /// the right and bottom edges (the page grows to take it).
    fn stroke_local(&self, page: usize, wx: f64, wy: f64) -> Option<(f64, f64)> {
        if !self.state.borrow().grow_pages {
            return self.clamped_local(page, wx, wy);
        }
        let (lx, ly) = self.page_local(page, wx, wy)?;
        let (pw, ph) = self.page_size(page)?;
        Some((lx.clamp(0.0, pw + GROW_REACH), ly.clamp(0.0, ph + GROW_REACH)))
    }

    /// Removes strokes/shapes on `page` within the eraser radius of the point.
    fn erase_at(&self, page: usize, lx: f64, ly: f64) {
        let radius = self.state.borrow().eraser_width / 2.0;
        let mut st = self.state.borrow_mut();
        let partial = st.eraser_partial;
        let State { doc, draw_op, cache, .. } = &mut *st;
        let Some(Document { pages, layers, .. }) = doc.as_mut() else {
            return;
        };
        let Some(p) = pages.get_mut(page) else {
            return;
        };
        let mut changed = false;
        let mut kept = Vec::with_capacity(p.annotations.len());
        for a in p.annotations.drain(..) {
            // Cutting, only the line itself counts: a filled shape's inside
            // has nothing to cut.
            let hit = match &a.kind {
                AnnotationKind::Shape(s) if partial => {
                    point_near_polyline(&shape_polyline(s), s.shape.closed(), lx, ly, radius + s.width / 2.0)
                }
                kind => eraser_hits(kind, lx, ly, radius),
            };
            if !layer_editable(layers, a.layer) || !hit {
                kept.push(a);
                continue;
            }
            changed = true;
            // Cut apart, the pieces take the annotation's place (and so
            // its place in the stacking order).
            if partial {
                let strokes = erasable_strokes(&a.kind);
                let pieces = strokes.iter().flat_map(|stroke| erase_from_stroke(stroke, (lx, ly), radius));
                kept.extend(pieces.map(|piece| Annotation {
                    id: Uuid::new_v4(),
                    layer: a.layer,
                    kind: AnnotationKind::Stroke(piece),
                }));
            }
        }
        p.annotations = kept;
        if changed {
            cache.remove(&page);
            if let Some(Draw::Erase { changed, .. }) = draw_op {
                *changed = true;
            }
        }
    }

    /// Commits the active pen/shape/erase gesture into the model (one undo entry).
    fn finish_draw(&self) {
        let op = self.state.borrow_mut().draw_op.take();
        self.state.borrow_mut().draw_origin = (0.0, 0.0);
        let Some(op) = op else {
            return;
        };
        match op {
            Draw::Stroke { page, mut points, mut pressures, pressured, color, width, mut model, marker, dash, hold } => {
                // Held into a shape: the shape goes on the page instead.
                if let Some(shape) = hold.shape {
                    self.record_change();
                    self.push_annotation(page, AnnotationKind::Shape(shape));
                    self.area.queue_draw();
                    return;
                }
                let raw = model.started.elapsed().as_secs_f64();
                let time = model.cap_time(raw).max(model.last_time + 1e-4);
                let (pos, pressure) = (model.last_pos, model.last_pressure);
                for (point, p) in model.feed(ModelerInputEventType::Up, pos, time, pressure) {
                    points.push(point);
                    pressures.push(p);
                }
                if points.is_empty() {
                    return;
                }
                if !pressured {
                    pressures.clear();
                }
                // A stroke meant as a straight line (an underline, a margin
                // rule) becomes one. Pen lines also move onto the grid;
                // highlighter lines stay where they were drawn, since they
                // are there to cover something that already has a position.
                let (straighten, grid) = {
                    let st = self.state.borrow();
                    (st.straighten && !st.alt, (st.snap.enabled && !st.alt && !marker).then_some(st.snap))
                };
                if straighten
                    && let Some(page_size) = self.page_size(page)
                    && let Some(line) = straighten_stroke(&points, grid, page_size)
                {
                    // A straightened line is drawn evenly.
                    points = line;
                    pressures.clear();
                }
                self.record_change();
                // A stroke written past the page's right or bottom edge
                // makes room for itself (the same undo step).
                if self.state.borrow().grow_pages {
                    let (x, y, w, h) = bounds_of_points(&points);
                    let reach = width / 2.0 + GROW_PAD;
                    let mut st = self.state.borrow_mut();
                    if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page))
                        && let Some(margins) = grown_margins(p, (x + w + reach, y + h + reach))
                    {
                        set_margins(p, margins);
                        st.cache.remove(&page);
                        drop(st);
                        self.update_layout();
                    }
                }
                self.push_annotation(page, AnnotationKind::Stroke(StrokeAnnotation {
                    points: points.into(),
                    color,
                    width,
                    pressures: pressures.into(),
                    dash,
                    dash_start: 0.0,
                }));
            }
            Draw::Shape { page, shape, origin, start, end, color, width, fill, dash, moved } => {
                // A tap (a press that barely moved) with a fill chosen
                // fills the shape under it instead of drawing a new one.
                if !moved
                    && !fill.is_none()
                    && shape.closed()
                    && self.fill_shape_at(page, origin, fill)
                {
                    return;
                }
                // Nor does any other tap leave a speck of a shape (what was
                // shown of one while pressed goes too).
                if !moved || ((start.0 - end.0).abs() < 1.0 && (start.1 - end.1).abs() < 1.0) {
                    self.area.queue_draw();
                    return;
                }
                self.record_change();
                self.push_annotation(
                    page,
                    AnnotationKind::Shape(ShapeAnnotation {
                        shape,
                        x0: start.0,
                        y0: start.1,
                        x1: end.0,
                        y1: end.1,
                        color,
                        width,
                        fill,
                        corners: Vec::new(),
                        dash,
                    }),
                );
            }
            Draw::Erase { baseline, changed } => {
                if changed {
                    self.state.borrow_mut().history.record(baseline);
                }
            }
        }
        self.area.queue_draw();
    }

    /// Fills the closed shape under the page point with `fill` (one step
    /// to undo); false if there is none, or it is filled so already.
    fn fill_shape_at(&self, page: usize, point: (f64, f64), fill: ShapeFill) -> bool {
        let filled = {
            let st = self.state.borrow();
            st.doc.as_ref().and_then(|d| Some((d.pages.get(page)?, &d.layers))).and_then(|(p, layers)| {
                filled_at(&p.annotations, layers, point, fill)
            })
        };
        let Some(annotations) = filled else {
            return false;
        };
        self.record_change();
        let mut st = self.state.borrow_mut();
        if let Some(p) = st.doc.as_mut().and_then(|d| d.pages.get_mut(page)) {
            p.annotations = annotations;
        }
        st.cache.remove(&page);
        drop(st);
        self.area.queue_draw();
        true
    }

    fn push_annotation(&self, page: usize, kind: AnnotationKind) {
        let Some(layer) = self.drawing_layer() else {
            return;
        };
        let mut st = self.state.borrow_mut();
        let zoom = st.render_zoom();
        let State { doc, cache, .. } = &mut *st;
        let Some(Document { pages, layers, .. }) = doc.as_mut() else {
            return;
        };
        // Drawn over the page's render only if nothing shown is above it.
        let on_top = layers.iter().skip(layer_rank(layers, layer) + 1).all(|l| !l.visible);
        let Some(p) = pages.get_mut(page) else {
            return;
        };
        // Drawn onto the page's render as it is, if it has one of the
        // right size; else the page is put together again.
        if !(on_top && cache.draw_onto(page, page_pixels(p, zoom), zoom, &kind)) {
            cache.remove(&page);
        }
        p.annotations.push(Annotation { id: Uuid::new_v4(), layer, kind });
    }

    /// Inserts encoded image bytes (PNG/JPEG/... kept verbatim) as a new
    /// annotation centered on the current page: natural size (px -> pt at
    /// 96 dpi), capped to a fraction of the page, selected for immediate
    /// moving/resizing. Not onto a hidden or locked layer.
    pub fn insert_image_bytes(&self, bytes: Vec<u8>) -> anyhow::Result<()> {
        if self.state.borrow().doc.is_some() && self.layer_to_draw().is_none() {
            return Ok(());
        }
        let bytes: std::sync::Arc<[u8]> = bytes.into();
        let (natural_w, natural_h) =
            picture_size(&bytes).ok_or_else(|| anyhow::anyhow!("The image could not be decoded."))?;

        let (page, pw, ph) = {
            let st = self.state.borrow();
            let current = st.current;
            let (pw, ph) = st
                .doc
                .as_ref()
                .and_then(|d| d.pages.get(current))
                .map(|p| (p.width, p.height))
                .ok_or_else(|| anyhow::anyhow!("No document is open."))?;
            (current, pw, ph)
        };

        // CSS pixel -> PDF point (96 dpi -> 72 pt/inch).
        let (mut w, mut h) = (natural_w as f64 * 0.75, natural_h as f64 * 0.75);
        if w <= 0.0 || h <= 0.0 {
            anyhow::bail!("The image is empty.");
        }
        let scale = (IMAGE_INSERT_MAX_FRACTION * pw / w)
            .min(IMAGE_INSERT_MAX_FRACTION * ph / h)
            .min(1.0);
        w *= scale;
        h *= scale;

        // Centered, then onto the grid (still fully on the page).
        let (mut x, mut y) = ((pw - w) / 2.0, (ph - h) / 2.0);
        if let Some(grid) = self.active_snap() {
            x = grid.coord(x, (pw - w).max(0.0));
            y = grid.coord(y, (ph - h).max(0.0));
        }

        self.record_change();
        self.push_annotation(page, AnnotationKind::Image(ImageAnnotation { x, y, width: w, height: h, bytes, crop: None }));
        {
            let mut st = self.state.borrow_mut();
            let id = st
                .doc
                .as_ref()
                .and_then(|d| d.pages.get(page))
                .and_then(|p| p.annotations.last())
                .map(|a| a.id);
            if let Some(id) = id {
                // The Lasso tool tracks its selection as a group, even of one.
                if st.tool == Tool::Lasso {
                    st.selected = None;
                    st.lasso_selected = Some((page, vec![id]));
                } else {
                    st.selected = Some((page, id));
                }
            }
        }
        self.area.queue_draw();
        Ok(())
    }

    /// Sets the pointer cursor to match the active tool (sized to the tool where it
    /// makes sense: text caret to font size, eraser ring to eraser size).
    fn update_cursor(&self) {
        let (tool, z, text_size, eraser_width) = {
            let st = self.state.borrow();
            (st.tool, st.zoom, st.text_size, st.eraser_width)
        };
        // The laser pointer's dot is the pointer.
        if self.laser_on() {
            self.area.set_cursor_from_name(Some("none"));
            return;
        }
        let cursor = match tool {
            Tool::Text => text_cursor((text_line_height(text_size) * z).round() as i32),
            Tool::Eraser => circle_cursor((eraser_width * z).round() as i32),
            Tool::Pen | Tool::Marker | Tool::Shape => plus_cursor(),
            Tool::Select | Tool::Lasso | Tool::Markdown | Tool::Latex => None,
        };
        self.area.set_cursor(cursor.as_ref());
    }

    fn update_layout(&self) {
        let (w, h) = {
            let mut st = self.state.borrow_mut();
            st.layout_revision += 1;
            let (tops, content) = match st.doc.as_ref() {
                Some(doc) if let Some(presenting) = st.presenting => {
                    let (view_w, view_h) = presenting.view;
                    let tops = presenting_tops(&doc.pages, st.zoom, view_h);
                    let height = tops.last().copied().unwrap_or(0.0);
                    (tops, (view_w, height))
                }
                Some(doc) => {
                    let tops = page_tops(&doc.pages, st.zoom);
                    let widest = doc.pages.iter().map(|p| p.width * st.zoom).fold(0.0, f64::max);
                    let height = tops.last().copied().unwrap_or(PAGE_GAP);
                    (tops, (widest + 2.0 * PAGE_GAP, height))
                }
                None => (Vec::new(), (0.0, 0.0)),
            };
            st.tops = tops;
            st.content = content;
            content
        };
        self.area.set_content_width(w as i32);
        self.area.set_content_height(h as i32);
        self.area.queue_draw();
        self.recompute_current();
    }
}

/// The frame around the Lasso selection on `page`, if there is one there.
fn lasso_selection_bounds(st: &State, page: usize) -> Option<(f64, f64, f64, f64)> {
    let (sel_page, ids) = st.lasso_selected.as_ref()?;
    if *sel_page != page {
        return None;
    }
    let annotations = &st.doc.as_ref()?.pages.get(page)?.annotations;
    union_rects(annotations.iter().filter(|a| ids.contains(&a.id)).map(|a| annotation_bounds(&a.kind)))
}

/// The corners of an (x, y, w, h) frame: top-left, top-right, bottom-left,
/// bottom-right - so corner `i`'s opposite is corner `3 - i`.
fn frame_corners((x, y, w, h): (f64, f64, f64, f64)) -> [(f64, f64); 4] {
    [(x, y), (x + w, y), (x, y + h), (x + w, y + h)]
}

/// Horizontal and vertical scale for a resize that drags `handle` to
/// `pointer` while `anchor` (the opposite corner) stays put. The result
/// never flips the frame, never shrinks it below `MIN_SCALE`, and keeps it
/// on a `page`-sized page. `uniform` scales both axes by the same factor.
fn scale_factors(
    handle: (f64, f64),
    anchor: (f64, f64),
    pointer: (f64, f64),
    uniform: bool,
    page: (f64, f64),
) -> (f64, f64) {
    // One axis: the wanted factor, and the largest one that stays on the
    // page. A frame with no extent along the axis (a straight line) can't be
    // scaled along it at all.
    let axis = |handle: f64, anchor: f64, pointer: f64, max: f64| -> Option<(f64, f64)> {
        let span = handle - anchor;
        if span.abs() < 1e-6 {
            return None;
        }
        let room = if span > 0.0 { max - anchor } else { anchor };
        Some((((pointer - anchor) / span).max(MIN_SCALE), (room / span.abs()).max(MIN_SCALE)))
    };
    let x = axis(handle.0, anchor.0, pointer.0, page.0);
    let y = axis(handle.1, anchor.1, pointer.1, page.1);
    if uniform {
        let wanted = match (x, y) {
            (Some((sx, _)), Some((sy, _))) => sx.max(sy),
            (Some((s, _)), None) | (None, Some((s, _))) => s,
            (None, None) => 1.0,
        };
        let limit = x.map_or(f64::MAX, |(_, limit)| limit).min(y.map_or(f64::MAX, |(_, limit)| limit));
        let s = wanted.min(limit);
        (s, s)
    } else {
        (x.map_or(1.0, |(s, limit)| s.min(limit)), y.map_or(1.0, |(s, limit)| s.min(limit)))
    }
}

/// Returns a copy of `kind` scaled by `(sx, sy)` away from the fixed point
/// `anchor`. Strokes and shapes stretch freely (their line width stays);
/// text, formulas and images take `sx` for both axes - callers scale those
/// uniformly (see `LassoOp::Scale::uniform`).
fn scale_annotation(kind: &AnnotationKind, anchor: (f64, f64), sx: f64, sy: f64) -> AnnotationKind {
    let (ax, ay) = anchor;
    let map = |x: f64, y: f64| (ax + (x - ax) * sx, ay + (y - ay) * sy);
    match kind {
        AnnotationKind::Text(t) => {
            let mut t = t.clone();
            (t.x, t.y) = map(t.x, t.y);
            t.size = (t.size * sx).clamp(TEXT_MIN_SIZE, TEXT_MAX_SIZE);
            AnnotationKind::Text(t)
        }
        AnnotationKind::Stroke(s) => {
            let mut s = s.clone();
            s.points = s.points.iter().map(|p| map(p.0, p.1)).collect();
            AnnotationKind::Stroke(s)
        }
        AnnotationKind::Shape(s) => {
            let mut s = s.clone();
            (s.x0, s.y0) = map(s.x0, s.y0);
            (s.x1, s.y1) = map(s.x1, s.y1);
            s.corners = s.corners.iter().map(|&(x, y)| map(x, y)).collect();
            AnnotationKind::Shape(s)
        }
        AnnotationKind::Markdown(m) => {
            let mut m = m.clone();
            (m.x, m.y) = map(m.x, m.y);
            m.size = (m.size * sx).clamp(TEXT_MIN_SIZE, TEXT_MAX_SIZE);
            AnnotationKind::Markdown(m)
        }
        AnnotationKind::Latex(l) => {
            let mut l = l.clone();
            (l.x, l.y) = map(l.x, l.y);
            l.size = (l.size * sx).clamp(LATEX_MIN_SIZE, LATEX_MAX_SIZE);
            AnnotationKind::Latex(l)
        }
        AnnotationKind::Image(img) => {
            let mut img = img.clone();
            (img.x, img.y) = map(img.x, img.y);
            let s = sx.max(IMAGE_MIN_SIDE / img.width.min(img.height).max(1e-6));
            img.width *= s;
            img.height *= s;
            AnnotationKind::Image(img)
        }
    }
}

/// How the pointer's position is bent into a shape's end point.
#[derive(Clone, Copy, Default)]
struct ShapeRule {
    /// Rectangles become squares, ellipses circles.
    equal_sides: bool,
    /// Lines turn in 45° steps.
    angle_steps: bool,
    /// Lines that end within this many points of horizontal/vertical (and
    /// are flat enough to be meant that way) become exactly that. Only the
    /// direction changes - never how long the line is.
    axis_lock: Option<f64>,
}

/// Where a shape that starts at `start` and is dragged to `pointer` ends
/// under `rule`, kept on a `page`-sized page. `origin` is where the drag
/// really began (`start` may have moved onto the grid since): whether a line
/// was meant to be horizontal or vertical is read off the stroke of the
/// hand, origin to pointer, not off the corrected start.
fn constrain_shape_end(
    shape: ShapeKind,
    origin: (f64, f64),
    start: (f64, f64),
    pointer: (f64, f64),
    rule: ShapeRule,
    page: (f64, f64),
) -> (f64, f64) {
    let (dx, dy) = (pointer.0 - start.0, pointer.1 - start.1);
    // Space left on the page from `start` in the direction of `d`.
    let room = |start: f64, d: f64, max: f64| if d >= 0.0 { max - start } else { start };
    match shape {
        ShapeKind::Line | ShapeKind::Arrow => {
            if rule.angle_steps {
                let step = std::f64::consts::FRAC_PI_4;
                let angle = (dy.atan2(dx) / step).round() * step;
                let (ux, uy) = (angle.cos(), angle.sin());
                // Shorten rather than bend a line that would leave the page.
                let mut len = dx.hypot(dy);
                if ux.abs() > 1e-9 {
                    len = len.min(room(start.0, ux, page.0) / ux.abs());
                }
                if uy.abs() > 1e-9 {
                    len = len.min(room(start.1, uy, page.1) / uy.abs());
                }
                return (start.0 + len * ux, start.1 + len * uy);
            }
            // "Flat enough": under about 14 degrees, so a short line drawn
            // at a slant on purpose is left alone.
            let (hx, hy) = ((pointer.0 - origin.0).abs(), (pointer.1 - origin.1).abs());
            match rule.axis_lock {
                Some(tolerance) if hy <= tolerance && hx >= 4.0 * hy => (pointer.0, start.1),
                Some(tolerance) if hx <= tolerance && hy >= 4.0 * hx => (start.0, pointer.1),
                _ => pointer,
            }
        }
        // Not drawn with the shape tool; it is held into being (see
        // `recognize_shape`).
        ShapeKind::Polygon => pointer,
        ShapeKind::Rectangle | ShapeKind::Ellipse => {
            if !rule.equal_sides {
                return pointer;
            }
            let side = dx.abs().max(dy.abs()).min(room(start.0, dx, page.0)).min(room(start.1, dy, page.1)).max(0.0);
            (start.0 + side.copysign(dx), start.1 + side.copysign(dy))
        }
    }
}

/// How far a stroke of the given length may stray from a straight line and
/// still be taken as one: a hand-drawn line drifts more the longer it gets.
fn straight_tolerance(length: f64) -> f64 {
    (length * 0.04).clamp(4.0, 10.0)
}

/// If `points` trace a (nearly) horizontal or vertical line, that line as
/// two points - exactly straight, as long as it was drawn, in the direction
/// it was drawn. With `grid`, it also moves onto the nearest grid line (the
/// coordinate across the line snaps; its length does not change).
fn straighten_stroke(points: &[(f64, f64)], grid: Option<SnapGrid>, page: (f64, f64)) -> Option<Vec<(f64, f64)>> {
    let (first, last) = (*points.first()?, *points.last()?);
    let (x, y, w, h) = bounds_of_points(points);
    let n = points.len() as f64;
    if w >= STRAIGHT_MIN_LENGTH && h <= straight_tolerance(w) {
        let mean = points.iter().map(|p| p.1).sum::<f64>() / n;
        let line_y = grid.map_or(mean, |g| g.coord(mean, page.1));
        let (from, to) = if first.0 <= last.0 { (x, x + w) } else { (x + w, x) };
        Some(vec![(from, line_y), (to, line_y)])
    } else if h >= STRAIGHT_MIN_LENGTH && w <= straight_tolerance(h) {
        let mean = points.iter().map(|p| p.0).sum::<f64>() / n;
        let line_x = grid.map_or(mean, |g| g.coord(mean, page.0));
        let (from, to) = if first.1 <= last.1 { (y, y + h) } else { (y + h, y) };
        Some(vec![(line_x, from), (line_x, to)])
    } else {
        None
    }
}

/// The shape a stroke held still at its end becomes: a line (straight
/// along an axis, and on `grid`, when it nearly is - see
/// `straighten_stroke`), a rectangle, an ellipse (a circle when nearly
/// round) or a triangle. Strokes too small or like none of them (writing,
/// a scribble, a tilted square) give `None` and stay as drawn.
fn recognize_shape(
    points: &[(f64, f64)],
    grid: Option<SnapGrid>,
    page: (f64, f64),
    color: Color,
    width: f64,
) -> Option<ShapeAnnotation> {
    let shape = |shape, (x0, y0): (f64, f64), (x1, y1): (f64, f64)| ShapeAnnotation {
        shape,
        x0,
        y0,
        x1,
        y1,
        color,
        width,
        fill: ShapeFill::NONE,
        corners: Vec::new(),
        dash: LineStyle::Solid,
    };
    let polygon = |corners: Vec<(f64, f64)>| {
        let (x, y, w, h) = bounds_of_points(&corners);
        ShapeAnnotation { shape: ShapeKind::Polygon, corners, ..shape(ShapeKind::Polygon, (x, y), (x + w, y + h)) }
    };
    let (first, last) = (*points.first()?, *points.last()?);
    let (x, y, w, h) = bounds_of_points(points);
    let size = w.hypot(h);
    if size < STRAIGHT_MIN_LENGTH {
        return None;
    }
    let dist = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);

    // An open stroke: a line, if it strays little from its ends' chord.
    let chord = dist(first, last);
    if chord >= STRAIGHT_MIN_LENGTH {
        let tolerance = straight_tolerance(chord);
        if points.iter().all(|&(px, py)| dist_point_segment(px, py, first, last) <= tolerance) {
            let line = straighten_stroke(points, grid, page).unwrap_or_else(|| vec![first, last]);
            return Some(shape(ShapeKind::Line, line[0], line[1]));
        }
    }
    if let Some((tail, tip)) = arrow_ends(points, size) {
        return Some(shape(ShapeKind::Arrow, tail, tip));
    }
    // The rest are closed: the stroke ends near where it began.
    if chord > 0.25 * size {
        return None;
    }

    // An ellipse fills its box: every point lies near the ellipse
    // through the box's edges. (A rectangle's corners stick out by a
    // good share, a triangle's sides fall well inside.)
    let (rx, ry) = (w / 2.0, h / 2.0);
    if rx.min(ry) >= STRAIGHT_MIN_LENGTH / 4.0 {
        let (cx, cy) = (x + rx, y + ry);
        let off: Vec<f64> = points.iter().map(|&(px, py)| (((px - cx) / rx).hypot((py - cy) / ry) - 1.0).abs()).collect();
        let mean = off.iter().sum::<f64>() / off.len() as f64;
        if mean <= 0.08 && off.iter().all(|&o| o <= 0.25) {
            // Nearly round: a circle, as wide as the box is on average.
            if (w - h).abs() <= 0.12 * w.max(h) {
                let r = (rx + ry) / 2.0;
                return Some(shape(ShapeKind::Ellipse, (cx - r, cy - r), (cx + r, cy + r)));
            }
            return Some(shape(ShapeKind::Ellipse, (x, y), (x + w, y + h)));
        }
    }

    // A polygon: its corners, then how many there are.
    let corners = closed_corners(points, size)?;
    let tolerance = (0.08 * size).max(4.0);
    let fits = points.iter().all(|&(px, py)| point_near_polyline(&corners, true, px, py, tolerance));
    if !fits {
        return None;
    }
    match *corners.as_slice() {
        [a, b, c] => {
            // Not a sliver: a fair part of a square on its longest side.
            let area = ((b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1)).abs() / 2.0;
            let longest = dist(a, b).max(dist(b, c)).max(dist(c, a));
            (area >= 0.15 * longest * longest).then(|| polygon(vec![a, b, c]))
        }
        [_, _, _, _] => {
            // Its sides run along the axes, give or take 12 degrees: a
            // rectangle. Else a tilted one (a diamond, a parallelogram),
            // as long as it bulges outwards all round.
            let upright = (0..4).all(|i| {
                let (a, b) = (corners[i], corners[(i + 1) % 4]);
                let angle = (b.1 - a.1).atan2(b.0 - a.0).abs().to_degrees();
                let off = angle.min((angle - 90.0).abs()).min((180.0 - angle).abs());
                off <= 12.0
            });
            if upright {
                let (bx, by, bw, bh) = bounds_of_points(&corners);
                return Some(shape(ShapeKind::Rectangle, (bx, by), (bx + bw, by + bh)));
            }
            let turns: Vec<f64> = (0..4)
                .map(|i| {
                    let (a, b, c) = (corners[i], corners[(i + 1) % 4], corners[(i + 2) % 4]);
                    (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0)
                })
                .collect();
            let convex = turns.iter().all(|&t| t > 0.0) || turns.iter().all(|&t| t < 0.0);
            convex.then(|| polygon(corners))
        }
        _ => None,
    }
}

/// If `points` (a stroke `size` across) draw an arrow in one go - the
/// shaft, then one barb out and back to the tip, then the other - its
/// tail and tip. Drawn head first (barb, tip, barb, tip, shaft) it is
/// one too.
fn arrow_ends(points: &[(f64, f64)], size: f64) -> Option<((f64, f64), (f64, f64))> {
    let dist = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
    let epsilon = (0.04 * size).max(3.0);
    let mut keep = vec![0];
    simplify(points, 0, epsilon, &mut keep);
    keep.push(points.len() - 1);
    let mut turns: Vec<(f64, f64)> = keep.into_iter().map(|i| points[i]).collect();
    turns.dedup_by(|b, a| dist(*a, *b) < epsilon);
    let tolerance = (0.06 * size).max(4.0);
    let fits = |turns: &[(f64, f64)]| {
        points.iter().all(|&(px, py)| point_near_polyline(turns, false, px, py, tolerance))
    };
    let shaped = |&[tail, tip, barb_a, back, barb_b]: &[(f64, f64); 5]| {
        let shaft = dist(tail, tip);
        let (a, b) = (dist(tip, barb_a), dist(back, barb_b));
        // Back at the tip, between barbs a fair share of the shaft long.
        let back_at_tip = dist(tip, back) <= (0.4 * a.min(b)).max(6.0);
        let sized = [a, b].iter().all(|&l| (0.08 * shaft..=0.6 * shaft).contains(&l));
        // Each barb leans back along the shaft, one on either side.
        let (ux, uy) = ((tail.0 - tip.0) / shaft, (tail.1 - tip.1) / shaft);
        let lean = |barb: (f64, f64), from: (f64, f64)| {
            let (bx, by) = (barb.0 - from.0, barb.1 - from.1);
            let length = bx.hypot(by);
            ((ux * bx + uy * by) / length, ux * by - uy * bx)
        };
        let ((cos_a, side_a), (cos_b, side_b)) = (lean(barb_a, tip), lean(barb_b, back));
        let angled = [cos_a, cos_b].iter().all(|&c| (0.3..=0.98).contains(&c));
        (shaft >= STRAIGHT_MIN_LENGTH && back_at_tip && sized && angled && side_a * side_b < 0.0)
            .then(|| (tail, ((tip.0 + back.0) / 2.0, (tip.1 + back.1) / 2.0)))
    };
    let five: &[(f64, f64); 5] = turns.as_slice().try_into().ok()?;
    if !fits(&turns) {
        return None;
    }
    let reversed = [five[4], five[3], five[2], five[1], five[0]];
    shaped(five).or_else(|| shaped(&reversed))
}

/// The corners of a closed stroke `size` across (the diagonal of its box),
/// in drawing order: where it turns, found by Ramer-Douglas-Peucker from
/// the two points farthest apart (which, on a polygon, are corners).
/// Corners close together count as one, and one where the stroke runs on
/// nearly straight is none.
fn closed_corners(points: &[(f64, f64)], size: f64) -> Option<Vec<(f64, f64)>> {
    let dist = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
    let n = points.len() as f64;
    let middle = (points.iter().map(|p| p.0).sum::<f64>() / n, points.iter().map(|p| p.1).sum::<f64>() / n);
    let far = |from: (f64, f64)| {
        (0..points.len()).max_by(|&i, &j| dist(points[i], from).total_cmp(&dist(points[j], from)))
    };
    let start = far(middle)?;
    // The loop, starting (and ending) at `start`.
    let mut ring: Vec<(f64, f64)> = points[start..].iter().chain(&points[..start]).copied().collect();
    ring.push(ring[0]);
    let opposite = (0..ring.len()).max_by(|&i, &j| dist(ring[i], ring[0]).total_cmp(&dist(ring[j], ring[0])))?;
    let epsilon = (0.06 * size).max(3.0);
    let mut keep = vec![0];
    simplify(&ring[..=opposite], 0, epsilon, &mut keep);
    keep.push(opposite);
    simplify(&ring[opposite..], opposite, epsilon, &mut keep);
    let mut corners: Vec<(f64, f64)> = keep.into_iter().map(|i| ring[i]).collect();

    // Corners closer than this are one corner.
    let merge = 0.15 * size;
    loop {
        let count = corners.len();
        if count < 3 {
            return None;
        }
        let close = (0..count).find(|&i| dist(corners[i], corners[(i + 1) % count]) < merge);
        let flat = (0..count).find(|&i| {
            let (a, b, c) = (corners[(i + count - 1) % count], corners[i], corners[(i + 1) % count]);
            let (u, v) = ((a.0 - b.0, a.1 - b.1), (c.0 - b.0, c.1 - b.1));
            let cos = (u.0 * v.0 + u.1 * v.1) / (u.0.hypot(u.1) * v.0.hypot(v.1)).max(f64::EPSILON);
            // A turn of under about 25 degrees.
            cos < -0.9
        });
        match (close, flat) {
            (Some(i), _) => {
                let j = (i + 1) % count;
                corners[i] = ((corners[i].0 + corners[j].0) / 2.0, (corners[i].1 + corners[j].1) / 2.0);
                corners.remove(j);
            }
            (None, Some(i)) => {
                corners.remove(i);
            }
            (None, None) => return Some(corners),
        }
    }
}

/// Ramer-Douglas-Peucker: pushes the indexes (offset by `base`) of the
/// points of `run` between its ends that are kept, in order.
fn simplify(run: &[(f64, f64)], base: usize, epsilon: f64, keep: &mut Vec<usize>) {
    if run.len() < 3 {
        return;
    }
    let (a, b) = (run[0], run[run.len() - 1]);
    let (index, far) = run[1..run.len() - 1]
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| (i + 1, dist_point_segment(x, y, a, b)))
        .max_by(|p, q| p.1.total_cmp(&q.1))
        .unwrap_or((0, 0.0));
    if far > epsilon {
        simplify(&run[..=index], base, epsilon, keep);
        keep.push(base + index);
        simplify(&run[index..], base + index, epsilon, keep);
    }
}

/// What to change of how marks look; `None` stays as it is.
#[derive(Clone, Copy, Default)]
pub struct Restyle {
    pub color: Option<Color>,
    pub width: Option<f64>,
    pub fill: Option<FillChange>,
    pub dash: Option<LineStyle>,
}

/// The line style of a pen stroke or shape; the highlighter's (translucent)
/// strokes are always solid and have none to choose.
fn line_style(kind: &AnnotationKind) -> Option<LineStyle> {
    match kind {
        AnnotationKind::Stroke(s) if s.color.a >= 1.0 => Some(s.dash),
        AnnotationKind::Shape(s) => Some(s.dash),
        _ => None,
    }
}

/// `kind` with the changes that apply to it. Each stroke and shape keeps
/// its own opacity, so recoloring a highlighter stroke leaves it
/// translucent.
fn restyle_kind(kind: &AnnotationKind, change: Restyle) -> AnnotationKind {
    let Restyle { color, width, fill, .. } = change;
    let dash = |old: LineStyle| change.dash.filter(|_| line_style(kind).is_some()).unwrap_or(old);
    let tint = |old: Color| color.map_or(old, |new| Color { a: old.a, ..new });
    match kind {
        AnnotationKind::Stroke(s) => AnnotationKind::Stroke(StrokeAnnotation {
            color: tint(s.color),
            width: width.unwrap_or(s.width),
            dash: dash(s.dash),
            ..s.clone()
        }),
        AnnotationKind::Shape(s) => AnnotationKind::Shape(ShapeAnnotation {
            color: tint(s.color),
            width: width.unwrap_or(s.width),
            dash: dash(s.dash),
            // A line has nothing to fill.
            fill: fill.filter(|_| s.shape.closed()).map_or(s.fill, |change| s.fill.with(change)),
            ..s.clone()
        }),
        AnnotationKind::Text(t) => {
            let mut t = t.clone();
            if let Some(color) = color {
                for run in &mut t.runs {
                    run.style.color = color;
                }
            }
            AnnotationKind::Text(t)
        }
        other => other.clone(),
    }
}

/// Where page `index` starts (its top-left corner) in a drawing area
/// `area_w` wide, at zoom `z`.
fn page_origin(pages: &[SharedPage], tops: &[f64], z: f64, area_w: f64, index: usize) -> Option<(f64, f64)> {
    Some(((area_w - pages.get(index)?.width * z) / 2.0, *tops.get(index)?))
}

/// The page nearest to `point` (drawing area coordinates, in an area
/// `area_w` wide, at zoom `z`) and the point on it, in points -
/// which may lie beside the page or in the gap after it.
fn page_spot(pages: &[SharedPage], tops: &[f64], z: f64, area_w: f64, (x, y): (f64, f64)) -> Option<(usize, f64, f64)> {
    let i = page_slot(tops, y)?;
    let left = (area_w - pages.get(i)?.width * z) / 2.0;
    Some((i, (x - left) / z, (y - tops[i]) / z))
}

fn content_size(st: &State) -> (f64, f64) {
    st.content
}

/// Where each of `pages`' top edges is in the drawing area at zoom `z`
/// (they are stacked `PAGE_GAP` apart), then where the content ends.
fn page_tops(pages: &[SharedPage], z: f64) -> Vec<f64> {
    let mut tops = Vec::with_capacity(pages.len() + 1);
    let mut top = PAGE_GAP;
    for page in pages {
        tops.push(top);
        top += page.height * z + PAGE_GAP;
    }
    tops.push(top);
    tops
}

/// Where each of `pages`' top edges is while presenting (see `Presenting`):
/// page `i` centered in the `i`-th view-high band; then where the bands end.
fn presenting_tops(pages: &[SharedPage], z: f64, view_h: f64) -> Vec<f64> {
    let mut tops: Vec<f64> = pages
        .iter()
        .enumerate()
        .map(|(i, page)| i as f64 * view_h + ((view_h - page.height * z) / 2.0).max(0.0))
        .collect();
    tops.push(pages.len() as f64 * view_h);
    tops
}

/// How a page is fitted to the view.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Fit {
    Page,
    Width,
}

/// The zoom of a document while it isn't shown: `at`, or if it was fitted
/// to the view, how, and the size the view had.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    pub at: f64,
    pub fit: Option<Fit>,
    view: (f64, f64),
}

impl Zoom {
    /// The page just whole in the view: 100 %.
    pub const WHOLE_PAGE: Zoom = Zoom { at: 1.0, fit: Some(Fit::Page), view: (0.0, 0.0) };
}

/// The zoom at which a page of `size` (in points) fits a `view`, with
/// `side_room` left free at either side, and above and below the gap there
/// is between pages.
fn fitting_zoom(fit: Fit, size: (f64, f64), view: (f64, f64), side_room: f64) -> f64 {
    let wide = (view.0 - 2.0 * side_room) / size.0.max(1.0);
    let high = (view.1 - 2.0 * PAGE_GAP) / size.1.max(1.0);
    match fit {
        Fit::Page => wide.min(high),
        Fit::Width => wide,
    }
    .clamp(MIN_ZOOM, MAX_ZOOM)
}

/// The zoom that fits each of `pages` whole into a `view`.
fn presenting_zoom(pages: &[SharedPage], (view_w, view_h): (f64, f64)) -> f64 {
    let widest = pages.iter().map(|p| p.width).fold(1.0, f64::max);
    let highest = pages.iter().map(|p| p.height).fold(1.0, f64::max);
    (view_w / widest).min(view_h / highest).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// The page whose slot - it and the gap after it - holds height `y`, by
/// `tops` (see `page_tops`): the first above everything, the last below
/// everything. `None` without pages.
fn page_slot(tops: &[f64], y: f64) -> Option<usize> {
    let pages = tops.len().checked_sub(1).filter(|&n| n > 0)?;
    Some(tops[1..pages].partition_point(|&top| top <= y))
}

/// Maps a widget-space click to a page index and page-local point (in PDF points).
fn hit_test(pages: &[SharedPage], tops: &[f64], zoom: f64, width: f64, x: f64, y: f64) -> Option<(usize, f64, f64)> {
    let i = page_slot(tops, y)?;
    let (page, top) = (pages.get(i)?, tops[i]);
    let (pw, ph) = (page.width * zoom, page.height * zoom);
    let left = (width - pw) / 2.0;
    (x >= left && x <= left + pw && y >= top && y <= top + ph).then(|| (i, (x - left) / zoom, (y - top) / zoom))
}

/// Moves the annotations `ids` to the end of `annotations` - drawn last, so
/// on top - or to the start, keeping their order among themselves and the
/// others' among theirs.
fn arrange(annotations: &mut Vec<Annotation>, ids: &[Uuid], to_front: bool) {
    let (mut moved, mut rest): (Vec<Annotation>, Vec<Annotation>) =
        std::mem::take(annotations).into_iter().partition(|a| ids.contains(&a.id));
    if to_front {
        rest.append(&mut moved);
        *annotations = rest;
    } else {
        moved.append(&mut rest);
        *annotations = moved;
    }
}

/// Topmost annotation (any kind) whose bounding box contains the page-local
/// point (in points).
/// Marks on hidden or locked layers can't be hit.
fn annotation_at(page: &Page, layers: &[Layer], lx: f64, ly: f64) -> Option<usize> {
    topmost_at(page, layers, lx, ly, |_| true)
}

/// Whether `kind` is a box with something typed.
fn holds_text(kind: &AnnotationKind) -> bool {
    matches!(kind, AnnotationKind::Text(_) | AnnotationKind::Markdown(_) | AnnotationKind::Latex(_))
}

/// Like `annotation_at`, of the annotations that are `wanted`.
fn topmost_at(page: &Page, layers: &[Layer], lx: f64, ly: f64, wanted: fn(&AnnotationKind) -> bool) -> Option<usize> {
    for (i, annotation) in painted(layers, &page.annotations).into_iter().rev() {
        if !wanted(&annotation.kind) || !layer_editable(layers, annotation.layer) {
            continue;
        }
        let (x, y, w, h) = annotation_bounds(&annotation.kind);
        if lx >= x && lx <= x + w && ly >= y && ly <= y + h {
            return Some(i);
        }
    }
    None
}

/// The characters of `t` with their styles, flattened across its runs:
/// each run's style made once and shared by its characters.
fn ann_glyphs(t: &TextAnnotation) -> Vec<Glyph> {
    t.runs
        .iter()
        .flat_map(|run| {
            let style = Rc::new(run.style.clone());
            run.text.chars().map(move |ch| Glyph { ch, style: style.clone() })
        })
        .collect()
}

/// The font family to ask cairo for, for a family a document names.
/// Documents keep the generic names ("Sans", "Serif", "Monospace") that
/// fontconfig resolves on Linux; Windows' font system doesn't know them, so
/// there they are taken to the fonts every Windows has. Files stay the same
/// on both.
pub(crate) fn system_family(family: &str) -> &str {
    if cfg!(windows) {
        match family.to_ascii_lowercase().as_str() {
            "sans" | "sans-serif" => return "Segoe UI",
            "serif" => return "Times New Roman",
            "monospace" | "mono" => return "Consolas",
            _ => {}
        }
    }
    family
}

/// Selects a glyph's font family, slant, and weight on the context.
fn apply_glyph_font(c: &cairo::Context, size: f64, style: &TextStyle) {
    let slant = if style.italic { cairo::FontSlant::Italic } else { cairo::FontSlant::Normal };
    let weight = if style.bold { cairo::FontWeight::Bold } else { cairo::FontWeight::Normal };
    c.select_font_face(system_family(&style.font), slant, weight);
    c.set_font_size(size);
}

/// Reference (ascent, line height) at `size` from the default font, so every glyph
/// on a line shares one baseline regardless of its family or weight.
pub(crate) fn line_metrics(c: &cairo::Context, size: f64) -> (f64, f64) {
    c.select_font_face(system_family("Sans"), cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    c.set_font_size(size);
    match c.font_extents() {
        Ok(e) => (e.ascent(), e.height().max(1.0)),
        Err(_) => (size * 0.8, size.max(1.0)),
    }
}

/// Per-caret x positions and line indices for a glyph run (index 0..=len).
struct TextLayout {
    positions: Vec<(f64, usize)>,
    line_height: f64,
    max_width: f64,
    line_count: usize,
}

/// Lays the glyphs out in lines: a new line at each newline, and where a
/// line would grow wider than `wrap`, at its last space (or, in a word
/// longer than the line, before the glyph that doesn't fit).
fn layout(c: &cairo::Context, size: f64, glyphs: &[Glyph], wrap: f64) -> TextLayout {
    let (_ascent, line_height) = line_metrics(c, size);
    let mut positions = Vec::with_capacity(glyphs.len() + 1);
    let mut x = 0.0_f64;
    let mut line = 0usize;
    // Where the current line starts, and where it could break (the position
    // after its last space), as indices into `positions`.
    let mut line_start = 0usize;
    let mut break_at: Option<usize> = None;
    positions.push((0.0, 0));
    for (i, g) in glyphs.iter().enumerate() {
        if g.ch == '\n' {
            line += 1;
            x = 0.0;
            positions.push((x, line));
            line_start = i + 1;
            break_at = None;
            continue;
        }
        apply_glyph_font(c, size, &g.style);
        let adv = fonts::advance(c, g.ch.encode_utf8(&mut [0; 4]));
        if x + adv > wrap && i > line_start && g.ch != ' ' {
            // Carry the part after the last space down (or just this glyph).
            let from = break_at.filter(|&b| b <= i && b > line_start).unwrap_or(i);
            let shift = positions[from].0;
            line += 1;
            for p in &mut positions[from..] {
                p.0 -= shift;
                p.1 = line;
            }
            x -= shift;
            line_start = from;
            break_at = None;
        }
        x += adv;
        positions.push((x, line));
        if g.ch == ' ' {
            break_at = Some(i + 1);
        }
    }
    // Each line is as wide as its last caret position.
    let max_width = positions.iter().fold(0.0_f64, |w, p| w.max(p.0));
    TextLayout { positions, line_height, max_width, line_count: line + 1 }
}

fn with_scratch<R>(f: impl FnOnce(&cairo::Context) -> R, fallback: R) -> R {
    let Ok(surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1) else {
        return fallback;
    };
    let Ok(c) = cairo::Context::new(&surface) else {
        return fallback;
    };
    f(&c)
}

/// Height of one text line (in points) for a given font size.
fn text_line_height(size: f64) -> f64 {
    with_scratch(|c| line_metrics(c, size).1, size.max(1.0))
}

/// Box (width, height) in points for a glyph run, honoring newlines.
#[cfg(test)]
fn measure_glyphs(size: f64, glyphs: &[Glyph]) -> (f64, f64) {
    with_scratch(
        |c| {
            let l = layout(c, size, glyphs, f64::INFINITY);
            (l.max_width.max(MIN_BOX_WIDTH), l.line_height * l.line_count as f64)
        },
        (MIN_BOX_WIDTH, size),
    )
}

/// Glyph index nearest to a point (dx, dy) relative to the box top-left.
fn cursor_in_layout(l: &TextLayout, dx: f64, dy: f64) -> usize {
    let target = ((dy / l.line_height).floor().max(0.0) as usize).min(l.line_count.saturating_sub(1));
    let mut best = 0usize;
    let mut best_dist = f64::MAX;
    let mut seen = false;
    for (i, &(x, line)) in l.positions.iter().enumerate() {
        if line == target {
            let dist = (x - dx).abs();
            if dist < best_dist {
                best_dist = dist;
                best = i;
            }
            seen = true;
        } else if seen {
            break;
        }
    }
    best
}

/// Draws the pages in `view` (x, y, width, height of the visible part, in
/// drawing area coordinates); returns whether some are shown from an
/// earlier zoom and still need rendering sharp. Renders of pages well out
/// of view are let go.
impl State {
    /// The zoom pages are rendered at: as many pixels as the screen shows.
    fn render_zoom(&self) -> f64 {
        self.zoom * self.scale
    }
}

/// A scroll position that holds at any zoom: how far down page `page` the
/// top of the view is (`y`, in points; negative in the gap above it), and
/// the horizontal scroll position.
#[derive(Clone, Copy, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct ViewPosition {
    pub page: usize,
    pub y: f64,
    pub x: f64,
}

impl ViewPosition {
    /// The top of the first page, with a little of the gap above it.
    pub const TOP: ViewPosition = ViewPosition { page: 0, y: -PAGE_GAP, x: 0.0 };
}

/// What the canvas keeps for a document besides the document itself - its
/// pages' renders, PDF texts and contents, and its undo history - handed
/// out with it when another one is shown (see `Canvas::take_open_document`),
/// to show it again at once and undo from where it was.
pub struct Caches {
    render_zoom: f64,
    cache: PageCache,
    page_texts: TextCache,
    search_texts: HashMap<(usize, usize), Rc<SearchText>>,
    outlines: HashMap<usize, Rc<Vec<OutlineEntry>>>,
    history: History,
    active_layer: Uuid,
}

impl Caches {
    /// Lets go of everything but the undo history (to free memory while
    /// the document isn't shown).
    pub fn history_only(self) -> Caches {
        Caches {
            render_zoom: 0.0,
            cache: PageCache::default(),
            page_texts: TextCache::default(),
            search_texts: HashMap::new(),
            outlines: HashMap::new(),
            history: self.history,
            active_layer: self.active_layer,
        }
    }
}

/// What a frame left to do: show pages sharper next frame (`unsharp`),
/// and have the PDF worker render backgrounds that weren't there yet.
struct Frame {
    unsharp: bool,
    wanted: Vec<(usize, Urgency)>,
}

/// Has the PDF worker render, in the background, the backgrounds of the
/// pages in `wanted` (not rendered or being rendered already); each is
/// put together when it comes and the page redrawn.
fn request_backgrounds(state: &Rc<RefCell<State>>, area: &gtk::DrawingArea, wanted: &[(usize, Urgency)]) {
    if wanted.is_empty() {
        return;
    }
    let mut st = state.borrow_mut();
    let (zoom, epoch) = (st.render_zoom(), st.doc_epoch);
    let State { doc, pdf, rendering, .. } = &mut *st;
    let (Some(doc), Some(pdf)) = (doc.as_ref(), pdf.as_ref()) else {
        return;
    };
    for &(index, urgency) in wanted {
        let Some(page) = doc.pages.get(index) else {
            continue;
        };
        let pixels = page_pixels(page, zoom);
        let key = BackgroundKey::of(page, pixels.0, pixels.1);
        if rendering.get(&index).is_some_and(|(k, _)| *k == key) {
            continue;
        }
        let Some((source, pdf_page, size)) = background_raster(page, zoom, pixels.0, pixels.1) else {
            continue;
        };
        let ticket = RenderTicket::default();
        if let Some((_, old)) = rendering.insert(index, (key.clone(), ticket.clone())) {
            old.cancel();
        }
        let raster = pdf.render_later(source, pdf_page, size, zoom, urgency, ticket);
        let (state, area) = (state.clone(), area.clone());
        glib::spawn_future_local(async move {
            // Called off: the page went out of view or changed.
            let Some(raster) = raster.await else {
                return;
            };
            let mut st = state.borrow_mut();
            let still_wanted = st.doc_epoch == epoch
                && st.render_zoom() == zoom
                && st.rendering.get(&index).is_some_and(|(k, _)| *k == key);
            if !still_wanted {
                return;
            }
            st.rendering.remove(&index);
            let State { doc, cache, .. } = &mut *st;
            let Some(page) = doc.as_ref().and_then(|d| d.pages.get(index)) else {
                return;
            };
            if BackgroundKey::of(page, pixels.0, pixels.1) != key {
                return;
            }
            // Failed: left white, as at once (so it isn't asked for again).
            let raster = raster.ok().and_then(|r| r.into_surface().ok());
            if let Some(background) = compose_background(page, zoom, pixels.0, pixels.1, raster) {
                cache.set_background(index, key, background);
            }
            drop(st);
            area.queue_draw();
        });
    }
}

/// The size of `page`'s render at `zoom`, in whole pixels.
fn page_pixels(page: &Page, zoom: f64) -> (i32, i32) {
    ((page.width * zoom).ceil() as i32, (page.height * zoom).ceil() as i32)
}

fn draw(state: &Rc<RefCell<State>>, ctx: &cairo::Context, width: i32, view: (f64, f64, f64, f64)) -> Frame {
    // Theme-aware canvas backdrop: dark grey in dark mode, a light grey in light
    // mode that still reads as distinct from the white page.
    let presenting = state.borrow().presenting.is_some();
    let (r, g, b) = if presenting {
        (0.0, 0.0, 0.0)
    } else if adw::StyleManager::default().is_dark() {
        CANVAS_BG_DARK
    } else {
        CANVAS_BG_LIGHT
    };
    // In night mode the backdrop is the scrolled view's, behind (see
    // `Canvas::set_night`) - save while presenting: black, which the filter
    // makes of white.
    match (state.borrow().night, presenting) {
        (false, _) => {
            ctx.set_source_rgb(r, g, b);
            let _ = ctx.paint();
        }
        (true, true) => {
            ctx.set_source_rgb(1.0, 1.0, 1.0);
            let _ = ctx.paint();
        }
        (true, false) => {}
    }

    let mut st = state.borrow_mut();
    let State {
        doc,
        pdf,
        search,
        crop,
        page_texts,
        pdf_selection,
        marker_color,
        zoom,
        cache,
        place_kind,
        editing,
        dragging,
        selected,
        draw_op,
        lasso_selected,
        lasso_op,
        show_grid,
        snap,
        live_zoom,
        refine_ready,
        rendering,
        tops,
        scale,
        ..
    } = &mut *st;
    let mut wanted = Vec::new();
    let Some(doc) = doc.as_ref() else {
        return Frame { unsharp: false, wanted };
    };
    // During a zoom gesture the layout stays put and is only scaled.
    let live = *live_zoom;
    if let Some(live) = live {
        let (ox, oy) = live.shows((0.0, 0.0));
        ctx.translate(ox, oy);
        ctx.scale(live.scale, live.scale);
    }
    // One page shown from an earlier zoom may be rendered sharp per frame.
    let mut budget = usize::from(std::mem::take(refine_ready));
    let mut unsharp = false;
    let z = *zoom;
    // What pages are rendered at: as many pixels as the screen has.
    let rz = z * *scale;
    let grid = show_grid.then_some(*snap);
    let overlay = Overlay {
        place_kind: *place_kind,
        editing: editing.as_ref(),
        dragging: dragging.as_ref(),
        selected: *selected,
        drawing: draw_op.as_ref(),
        lasso_selected: lasso_selected.as_ref(),
        lasso_op: lasso_op.as_ref(),
        layers: &doc.layers,
    };

    // The visible band, in the coordinates the pages are laid out in.
    let (_, vy, _, vh) = view;
    let (cy0, cy1) = match live {
        Some(live) => (live.under((0.0, vy)).1, live.under((0.0, vy + vh)).1),
        None => (vy, vy + vh),
    };
    let mut shown_pages: Option<(usize, usize)> = None;

    // From the page whose slot reaches into view on.
    let first = page_slot(tops, cy0).filter(|&i| i < doc.pages.len()).unwrap_or(0);
    let mut y = tops.get(first).copied().unwrap_or(PAGE_GAP);
    for (i, page) in doc.pages.iter().enumerate().skip(first) {
        let pw = page.width * z;
        let ph = page.height * z;
        let x = ((width as f64) - pw) / 2.0;

        if y > cy1 {
            break;
        }
        if y + ph >= cy0 {
            shown_pages = Some(shown_pages.map_or((i, i), |(first, _)| (first, i)));
            // A render at this zoom; else one put together now, if its
            // background is there (or needs no worker) - and, for a page
            // still shown from before the zoom changed, it is its turn;
            // else the render from before, scaled, or a plain sheet, while
            // zooming or until the worker has rendered the background.
            // Each with how much to scale it by: from the zoom it was
            // rendered at to the zoom on show.
            let stale = || cache.stale(&i).map(|(surface, at)| (surface.clone(), z / at));
            let shown = match cache.get(&i).cloned() {
                Some(surface) => Some((surface, z / rz)),
                None if live.is_some() => stale(),
                None => {
                    let (pwi, phi) = page_pixels(page, rz);
                    let ready = pdf.is_none()
                        || background_raster(page, rz, pwi, phi).is_none()
                        || cache.background(i, &BackgroundKey::of(page, pwi, phi)).is_some();
                    let before = stale();
                    match before {
                        Some(before) if !ready || budget == 0 => {
                            if ready {
                                unsharp = true;
                            } else {
                                wanted.push((i, Urgency::Now));
                            }
                            Some(before)
                        }
                        None if !ready => {
                            wanted.push((i, Urgency::Now));
                            None
                        }
                        _ => {
                            if before.is_some() {
                                budget -= 1;
                            }
                            page_surface(pdf.as_ref(), cache, i, page, &doc.layers, rz, pwi, phi).map(|surface| (surface, z / rz))
                        }
                    }
                }
            };
            match shown {
                Some((surface, 1.0)) => {
                    let _ = ctx.set_source_surface(&surface, x, y);
                    let _ = ctx.paint();
                }
                Some((surface, factor)) => {
                    let _ = ctx.save();
                    ctx.translate(x, y);
                    ctx.scale(factor, factor);
                    let _ = ctx.set_source_surface(&surface, 0.0, 0.0);
                    let _ = ctx.paint();
                    let _ = ctx.restore();
                }
                None => {
                    ctx.rectangle(x, y, pw, ph);
                    ctx.set_source_rgb(1.0, 1.0, 1.0);
                    let _ = ctx.fill();
                }
            }

            if !presenting {
                ctx.rectangle(x, y, pw, ph);
                ctx.set_source_rgba(0.0, 0.0, 0.0, 0.35);
                ctx.set_line_width(1.0);
                let _ = ctx.stroke();
            }

            let _ = ctx.save();
            ctx.translate(x, y);
            ctx.scale(z, z);
            if let Some(grid) = grid {
                draw_snap_grid(ctx, &grid, page.width, page.height, z);
            }
            draw_overlay(ctx, page, i, z, &overlay);
            if let Some(search) = search.as_ref() {
                draw_search_hits(ctx, search, i, z);
            }
            if let Some(op) = crop.as_ref().filter(|op| op.page == i) {
                draw_crop(ctx, op, z);
            }
            if let Some(selection) = pdf_selection.filter(|s| s.page == i)
                && let Some(key) = text_key(page)
                && let Some(text) = page_texts.peek(&key)
            {
                draw_pdf_selection(ctx, text, &selection, *marker_color);
            }
            let _ = ctx.restore();
        }

        y += ph + PAGE_GAP;
    }
    // Keep the renders of the pages in view and a few either side (for
    // scrolling back and forth); let the rest go, and call off renders of
    // pages that went that far out of view.
    let near = shown_pages.map(|(first, last)| (first.saturating_sub(KEEP_RENDERED), last + KEEP_RENDERED));
    match near {
        Some((from, to)) => cache.keep_near(from, to),
        None => cache.clear(),
    }
    rendering.retain(|index, (_, ticket)| {
        let keep = near.is_some_and(|(from, to)| (from..=to).contains(index));
        if !keep {
            ticket.cancel();
        }
        keep
    });
    // Have the backgrounds of the pages either side rendered meanwhile,
    // to show them at once when scrolled to.
    if live.is_none()
        && pdf.is_some()
        && let Some((from, to)) = near
    {
        for i in (from..=to.min(doc.pages.len().saturating_sub(1))).filter(|i| cache.get(i).is_none()) {
            let page = &doc.pages[i];
            let (pwi, phi) = page_pixels(page, rz);
            if background_raster(page, rz, pwi, phi).is_some()
                && cache.background(i, &BackgroundKey::of(page, pwi, phi)).is_none()
                && !wanted.iter().any(|&(w, _)| w == i)
            {
                wanted.push((i, Urgency::Soon));
            }
        }
    }
    Frame { unsharp, wanted }
}

/// Marks the search hits on page `page`: all of them in a light yellow,
/// the current one stronger and outlined.
fn draw_search_hits(c: &cairo::Context, search: &Search, page: usize, zoom: f64) {
    let first = search.hits.partition_point(|(p, _)| *p < page);
    let on_page = search.hits.iter().enumerate().skip(first).take_while(|(_, (p, _))| *p == page);
    for (i, (_, rects)) in on_page {
        let current = i == search.current;
        for &(x, y, w, h) in rects {
            c.rectangle(x - 1.0, y - 1.0, w + 2.0, h + 2.0);
            if current {
                c.set_source_rgba(1.0, 0.55, 0.0, 0.40);
                let _ = c.fill_preserve();
                c.set_source_rgba(0.85, 0.40, 0.0, 0.9);
                c.set_line_width(1.5 / zoom);
                let _ = c.stroke();
            } else {
                c.set_source_rgba(1.0, 0.85, 0.0, 0.35);
                let _ = c.fill();
            }
        }
    }
}

/// The box the whole of `img` would take, uncropped, at its current scale.
fn uncropped_box(img: &ImageAnnotation) -> Rect {
    let (cx, cy, cw, ch) = img.crop.unwrap_or((0.0, 0.0, 1.0, 1.0));
    let (w, h) = (img.width / cw.max(1e-6), img.height / ch.max(1e-6));
    (img.x - cx * w, img.y - cy * h, w, h)
}

/// `img` showing the part `keep` of its uncropped box `full`.
fn cropped_picture(img: &ImageAnnotation, full: Rect, keep: Rect) -> ImageAnnotation {
    let (fx, fy, fw, fh) = full;
    let (kx, ky, kw, kh) = keep;
    let whole = (kx - fx).abs() < 1e-6 && (ky - fy).abs() < 1e-6 && (kw - fw).abs() < 1e-6 && (kh - fh).abs() < 1e-6;
    ImageAnnotation {
        x: kx,
        y: ky,
        width: kw,
        height: kh,
        bytes: img.bytes.clone(),
        crop: (!whole).then(|| ((kx - fx) / fw, (ky - fy) / fh, kw / fw, kh / fh)),
    }
}

/// The eight crop handles of box `keep`, clockwise from its top left.
fn crop_handles((x, y, w, h): Rect) -> [(f64, f64); 8] {
    let (mx, my, r, b) = (x + w / 2.0, y + h / 2.0, x + w, y + h);
    [(x, y), (mx, y), (r, y), (r, my), (r, b), (mx, b), (x, b), (x, my)]
}

/// The kept box after dragging `what` (a handle, or `CROP_MOVE`) by
/// (`dx`, `dy`) page points from `start`, kept inside `full` and at least
/// `CROP_MIN` on a side.
fn dragged_crop(what: usize, start: Rect, full: Rect, dx: f64, dy: f64) -> Rect {
    let (fx, fy, fw, fh) = full;
    let (fr, fb) = (fx + fw, fy + fh);
    let (sx, sy, sw, sh) = start;
    if what == CROP_MOVE {
        let x = (sx + dx).clamp(fx, (fr - sw).max(fx));
        let y = (sy + dy).clamp(fy, (fb - sh).max(fy));
        return (x, y, sw, sh);
    }
    let (mut l, mut t, mut r, mut b) = (sx, sy, sx + sw, sy + sh);
    let min_w = CROP_MIN.min(fw);
    let min_h = CROP_MIN.min(fh);
    // Which edges this handle moves.
    let (left, top, right, bottom) = match what {
        0 => (true, true, false, false),
        1 => (false, true, false, false),
        2 => (false, true, true, false),
        3 => (false, false, true, false),
        4 => (false, false, true, true),
        5 => (false, false, false, true),
        6 => (true, false, false, true),
        _ => (true, false, false, false),
    };
    if left {
        l = (l + dx).clamp(fx, r - min_w);
    }
    if right {
        r = (r + dx).clamp(l + min_w, fr);
    }
    if top {
        t = (t + dy).clamp(fy, b - min_h);
    }
    if bottom {
        b = (b + dy).clamp(t + min_h, fb);
    }
    (l, t, r - l, b - t)
}

/// Draws a picture being cropped: whole and faded, the kept part over it
/// at full strength, framed, with its eight handles.
fn draw_crop(c: &cairo::Context, op: &CropOp, zoom: f64) {
    let AnnotationKind::Image(img) = &op.annotation.kind else {
        return;
    };
    let (fx, fy, fw, fh) = op.full;
    let whole = ImageAnnotation { x: fx, y: fy, width: fw, height: fh, bytes: img.bytes.clone(), crop: None };
    c.push_group();
    draw_image(c, &whole);
    let _ = c.pop_group_to_source();
    let _ = c.paint_with_alpha(0.3);
    draw_image(c, &cropped_picture(img, op.full, op.keep));

    let (kx, ky, kw, kh) = op.keep;
    c.set_line_width(1.5 / zoom);
    c.set_source_rgb(0.81, 0.24, 0.13);
    c.rectangle(kx, ky, kw, kh);
    let _ = c.stroke();
    let half = HANDLE_HALF / zoom;
    for (hx, hy) in crop_handles(op.keep) {
        c.rectangle(hx - half, hy - half, half * 2.0, half * 2.0);
        c.set_source_rgb(1.0, 1.0, 1.0);
        let _ = c.fill_preserve();
        c.set_source_rgb(0.81, 0.24, 0.13);
        let _ = c.stroke();
    }
}

/// Shows PDF text being picked out: a highlight in the highlighter's
/// color, a plain selection in a light blue.
fn draw_pdf_selection(c: &cairo::Context, text: &PageText, selection: &PdfSelection, marker: Color) {
    let Some(chars) = text.chars.get(selection.range()) else {
        return;
    };
    if selection.highlight {
        c.set_source_rgba(marker.r, marker.g, marker.b, marker.a);
    } else {
        c.set_source_rgba(0.22, 0.47, 0.95, 0.30);
    }
    for (x, y, w, h) in line_boxes(chars) {
        c.rectangle(x, y, w, h);
    }
    let _ = c.fill();
}

/// The character of `text` at (`x`, `y`) on its page: with `exact`, only
/// one whose box (give or take a point) holds the point; else the nearest,
/// counting vertical distance three times so it keeps to the line.
fn char_at(text: &PageText, x: f64, y: f64, exact: bool) -> Option<usize> {
    let distance = |b: &CharBox| {
        let [x1, y1, x2, y2] = b.map(f64::from);
        let dx = (x1 - x).max(0.0).max(x - x2);
        let dy = (y1 - y).max(0.0).max(y - y2);
        dx + dy * 3.0
    };
    let real = text.chars.iter().enumerate().filter(|(_, (ch, [x1, y1, x2, y2]))| !ch.is_whitespace() && x2 > x1 && y2 > y1);
    if exact {
        real.filter(|(_, (_, b))| distance(b) <= 1.0).min_by(|a, b| distance(&a.1.1).total_cmp(&distance(&b.1.1))).map(|(i, _)| i)
    } else {
        real.min_by(|a, b| distance(&a.1.1).total_cmp(&distance(&b.1.1))).map(|(i, _)| i)
    }
}

/// A straight highlighter stroke over one line of text (`rect`): as tall
/// as the line, its round ends reaching just past the text. It runs the way
/// the box is longer, as lines on a turned page run up or down.
fn highlight_stroke((x, y, w, h): Rect, color: Color) -> StrokeAnnotation {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let (points, width) = if h > w {
        let inset = (w / 4.0).min(h / 2.0);
        ([(cx, y + inset), (cx, y + h - inset)], w)
    } else {
        let inset = (h / 4.0).min(w / 2.0);
        ([(x + inset, cy), (x + w - inset, cy)], h)
    };
    straight_stroke(points, width, color)
}

/// A line under one line of text, thin for its size: along the side the
/// letters stand on, which on a turned page is the left or right one.
fn underline_stroke(line: &TextLine, color: Color) -> StrokeAnnotation {
    let (x, y, w, h) = line.rect();
    let size = if line.turned() { w } else { h };
    let width = (size * 0.06).max(0.6);
    // The box reaches down as far as a "g" does; at its very end the line
    // is clear of the letters but not of the next line.
    let off = size * 0.05;
    let points = if !line.turned() {
        [(x, y + h - off), (x + w, y + h - off)]
    } else if line.last.1 > line.first.1 {
        [(x + off, y), (x + off, y + h)]
    } else {
        [(x + w - off, y + h), (x + w - off, y)]
    };
    straight_stroke(points, width, color)
}

fn straight_stroke(points: [(f64, f64); 2], width: f64, color: Color) -> StrokeAnnotation {
    StrokeAnnotation {
        points: Arc::from(points),
        color,
        width,
        pressures: Arc::default(),
        dash: LineStyle::Solid,
        dash_start: 0.0,
    }
}

/// One line of PDF text.
struct TextLine {
    /// Its box: x1, y1, x2, y2.
    edges: (f64, f64, f64, f64),
    /// How many characters it has, and the middles of the first and last.
    count: usize,
    first: (f64, f64),
    last: (f64, f64),
}

impl TextLine {
    fn rect(&self) -> Rect {
        let (x1, y1, x2, y2) = self.edges;
        (x1, y1, x2 - x1, y2 - y1)
    }

    /// Whether it runs up or down, as on a turned page.
    fn turned(&self) -> bool {
        (self.last.1 - self.first.1).abs() > (self.last.0 - self.first.0).abs()
    }
}

/// The boxes covering `chars`, one per line (see `text_lines`).
fn line_boxes(chars: &[(char, CharBox)]) -> Vec<Rect> {
    text_lines(chars).iter().map(TextLine::rect).collect()
}

/// The lines `chars` are in: characters whose boxes share most of their
/// height belong to the same line - or, on a turned page where lines run up
/// or down, most of their width. Whitespace adds nothing.
fn text_lines(chars: &[(char, CharBox)]) -> Vec<TextLine> {
    let mut lines: Vec<TextLine> = Vec::new();
    for &(ch, b) in chars {
        let [x1, y1, x2, y2] = b.map(f64::from);
        if ch.is_whitespace() || x2 <= x1 || y2 <= y1 {
            continue;
        }
        let (cx, cy) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
        let same_line = |line: &TextLine| {
            let (left, top, right, bottom) = line.edges;
            let across = cy > top && cy < bottom && x1 >= left - 1.0;
            // A line running up or down (or one character so far, which may
            // become one): the new one is below or above it, at most about
            // a letter away, as with a space between them.
            let upright = line.count == 1 || line.turned();
            let gap = (y1 - bottom).max(top - y2);
            let letter = if line.count == 1 { bottom - top } else { right - left };
            let down = upright && cx > left && cx < right && gap < letter.max(y2 - y1);
            across || down
        };
        match lines.last_mut() {
            Some(found) if same_line(found) => {
                found.count += 1;
                found.last = (cx, cy);
                let line = &mut found.edges;
                line.0 = line.0.min(x1);
                line.1 = line.1.min(y1);
                line.2 = line.2.max(x2);
                line.3 = line.3.max(y2);
            }
            _ => lines.push(TextLine { edges: (x1, y1, x2, y2), count: 1, first: (cx, cy), last: (cx, cy) }),
        }
    }
    lines
}

/// Draws the snap grid over a page (page-point coordinates, context scaled
/// to `zoom`): faint red hairlines that read apart from a page's own
/// ruling. Left out where its lines would be packed too tightly to see.
fn draw_snap_grid(c: &cairo::Context, grid: &SnapGrid, pw: f64, ph: f64, zoom: f64) {
    let size = grid.size.clamp(SnapGrid::MIN_SIZE, SnapGrid::MAX_SIZE);
    if size * zoom < 4.0 {
        return;
    }
    let first = grid.offset.rem_euclid(size);
    c.set_source_rgba(0.88, 0.18, 0.18, 0.32);
    c.set_line_width(1.0 / zoom);
    let mut x = first;
    while x <= pw {
        c.move_to(x, 0.0);
        c.line_to(x, ph);
        x += size;
    }
    let mut y = first;
    while y <= ph {
        c.move_to(0.0, y);
        c.line_to(pw, y);
        y += size;
    }
    let _ = c.stroke();
}

/// Draws a blank page's background ruling in page-point coordinates (the
/// context must already be scaled to zoom). `spacing` is the gap in points
/// between grid lines / dots / ruled lines, user-configurable per page.
pub(crate) fn draw_page_pattern(c: &cairo::Context, pattern: PagePattern, spacing: f64, width: f64, height: f64) {
    // Closer than can be told apart, it would only take forever.
    const MOST_MARKS: f64 = 4_000_000.0;
    if spacing.is_nan() || spacing <= 0.0 || (width / spacing) * (height / spacing) > MOST_MARKS {
        return;
    }
    match pattern {
        PagePattern::Plain => {}
        PagePattern::Grid => {
            c.set_source_rgba(0.0, 0.0, 0.0, 0.12);
            c.set_line_width(0.5);
            let mut x = spacing;
            while x < width {
                c.move_to(x, 0.0);
                c.line_to(x, height);
                x += spacing;
            }
            let mut y = spacing;
            while y < height {
                c.move_to(0.0, y);
                c.line_to(width, y);
                y += spacing;
            }
            let _ = c.stroke();
        }
        PagePattern::Dotted => {
            c.set_source_rgba(0.0, 0.0, 0.0, 0.35);
            let mut y = spacing;
            while y < height {
                let mut x = spacing;
                while x < width {
                    c.arc(x, y, 0.6, 0.0, std::f64::consts::TAU);
                    let _ = c.fill();
                    x += spacing;
                }
                y += spacing;
            }
        }
        PagePattern::Lined => {
            c.set_source_rgba(0.0, 0.0, 0.0, 0.15);
            c.set_line_width(0.5);
            let line_spacing = spacing * 1.5;
            let mut y = line_spacing;
            while y < height {
                c.move_to(0.0, y);
                c.line_to(width, y);
                y += line_spacing;
            }
            let _ = c.stroke();
        }
    }
}

/// The page `index` (`page`, `pw` x `ph` pixels at `zoom`) as shown: from
/// `cache`, or else its background (cached on its own, as only it costs a
/// trip to the PDF worker) with the annotations drawn over it.
#[allow(clippy::too_many_arguments)]
fn page_surface(
    pdf: Option<&PdfDocument>,
    cache: &mut PageCache,
    index: usize,
    page: &Page,
    layers: &[Layer],
    zoom: f64,
    pw: i32,
    ph: i32,
) -> Option<cairo::ImageSurface> {
    if let Some(surface) = cache.get(&index) {
        return Some(surface.clone());
    }
    if pw <= 0 || ph <= 0 {
        return None;
    }
    let key = BackgroundKey::of(page, pw, ph);
    let background = match cache.background(index, &key) {
        Some(background) => background,
        None => {
            let background = render_background(pdf, page, zoom, pw, ph)?;
            cache.set_background(index, key, background.clone());
            background
        }
    };
    let surface = with_annotations(&background, page, layers, zoom)?;
    cache.insert(index, surface.clone());
    Some(surface)
}

/// `page` at `zoom`: its `background` with its annotations drawn over it,
/// on a copy - or the background itself, for a page without any.
fn with_annotations(background: &cairo::ImageSurface, page: &Page, layers: &[Layer], zoom: f64) -> Option<cairo::ImageSurface> {
    let shown = painted(layers, &page.annotations);
    if shown.is_empty() {
        return Some(background.clone());
    }
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, background.width(), background.height()).ok()?;
    {
        let c = cairo::Context::new(&surface).ok()?;
        c.set_operator(cairo::Operator::Source);
        c.set_source_surface(background, 0.0, 0.0).ok()?;
        c.paint().ok()?;
        c.set_operator(cairo::Operator::Over);
        c.scale(zoom, zoom);
        for (_, annotation) in shown {
            draw_annotation(&c, &annotation.kind);
        }
    }
    Some(surface)
}

/// The worker render a page's background is made from - its PDF `source`,
/// page and pixel size - for the page `pw` x `ph` pixels at `zoom`; `None`
/// for paper.
fn background_raster(page: &Page, zoom: f64, pw: i32, ph: i32) -> Option<(usize, usize, (i32, i32))> {
    let PageKind::Pdf { page_index, source, turns } = page.kind else {
        return None;
    };
    // A plain PDF page (unturned, no room added) is rendered as big as it
    // is shown; else the PDF page inside the margins, unturned.
    if turns == 0 && page.margins.is_zero() {
        return Some((source, page_index, (pw, ph)));
    }
    let (_, _, bw, bh) = page.background_rect();
    let (bw_px, bh_px) = ((bw * zoom).round() as i32, (bh * zoom).round() as i32);
    Some((source, page_index, if turns % 2 == 1 { (bh_px, bw_px) } else { (bw_px, bh_px) }))
}

/// The page without its annotations - its PDF page (from the worker) or
/// paper - `pw` x `ph` pixels at `zoom`.
fn render_background(pdf: Option<&PdfDocument>, page: &Page, zoom: f64, pw: i32, ph: i32) -> Option<cairo::ImageSurface> {
    let raster = background_raster(page, zoom, pw, ph)
        .zip(pdf)
        .and_then(|((source, index, (w, h)), pdf)| pdf.render_page_argb(source, index, w, h, zoom).ok());
    compose_background(page, zoom, pw, ph, raster)
}

/// The page's background, `pw` x `ph` pixels at `zoom`, from the worker's
/// `raster` of its PDF page (see `background_raster`; `None` for paper,
/// or if the worker failed: then the page is left white).
fn compose_background(
    page: &Page,
    zoom: f64,
    pw: i32,
    ph: i32,
    raster: Option<cairo::ImageSurface>,
) -> Option<cairo::ImageSurface> {
    // A plain PDF page: the worker's raster - on white already - is the
    // whole background.
    if let PageKind::Pdf { turns: 0, .. } = page.kind
        && page.margins.is_zero()
        && let Some(surface) = &raster
        && (surface.width(), surface.height()) == (pw, ph)
    {
        return raster;
    }

    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, pw, ph).ok()?;
    {
        let c = cairo::Context::new(&surface).ok()?;
        match &page.kind {
            PageKind::Pdf { turns, .. } => {
                // poppler draws no page background, so lay down white first
                // (also the fallback if the sandboxed worker fails to render
                // for any reason - e.g. a malformed page).
                c.set_source_rgb(1.0, 1.0, 1.0);
                let _ = c.paint();
                // The PDF page sits inside the margins. A turned page is
                // rendered unturned, then painted turned.
                let (bx, by, bw, bh) = page.background_rect();
                let (bw_px, bh_px) = ((bw * zoom).round() as i32, (bh * zoom).round() as i32);
                if let Some(rendered) = &raster {
                    let _ = c.save();
                    c.translate((bx * zoom).round(), (by * zoom).round());
                    turn_context(&c, *turns, bw_px as f64, bh_px as f64);
                    let _ = c.set_source_surface(rendered, 0.0, 0.0);
                    let _ = c.paint();
                    let _ = c.restore();
                }
                // Where the PDF page ends and the added room begins: a
                // dashed line along each edge that has room beyond it.
                if !page.margins.is_zero() {
                    let (x0, y0) = ((bx * zoom).round() + 0.5, (by * zoom).round() + 0.5);
                    let (x1, y1) = (x0 + bw_px as f64 - 1.0, y0 + bh_px as f64 - 1.0);
                    let m = page.margins;
                    let edges = [
                        (m.left > 0.0, (x0, y0), (x0, y1)),
                        (m.top > 0.0, (x0, y0), (x1, y0)),
                        (m.right > 0.0, (x1, y0), (x1, y1)),
                        (m.bottom > 0.0, (x0, y1), (x1, y1)),
                    ];
                    for (_, (ax, ay), (ex, ey)) in edges.into_iter().filter(|(on, ..)| *on) {
                        c.move_to(ax, ay);
                        c.line_to(ex, ey);
                    }
                    c.set_source_rgba(0.0, 0.0, 0.0, 0.18);
                    c.set_line_width(1.0);
                    c.set_dash(&[4.0, 4.0], 0.0);
                    let _ = c.stroke();
                    c.set_dash(&[], 0.0);
                }
                // The worker's raster is already at pixel size; everything
                // drawn after it (the annotations) is in page points.
                c.scale(zoom, zoom);
            }
            PageKind::Blank { color, pattern, pattern_spacing } => {
                let Color { r, g, b, a } = *color;
                c.set_source_rgba(r, g, b, a);
                let _ = c.paint();
                c.scale(zoom, zoom);
                draw_page_pattern(&c, *pattern, *pattern_spacing, page.width, page.height);
            }
        }
    }
    Some(surface)
}

/// `render_document_to_pdf` into a file at `path`, for tests.
#[cfg(test)]
pub(crate) fn render_document_to_pdf_local(doc: &Document, path: &std::path::Path) -> anyhow::Result<()> {
    render_document_to_pdf(doc, std::fs::File::create(path)?)
}

/// Flattens `doc` into a real, multi-page PDF written to `out`: each
/// document page becomes one PDF page at its own size (in PDF points, so no
/// zoom/scale is applied - unlike `page_surface`, which rasterizes for
/// on-screen display). Any `PageKind::Pdf` page is rendered straight from
/// `doc`'s own embedded PDF bytes via local poppler handles (one per
/// embedded PDF).
///
/// Must only ever run inside the already-sandboxed export worker (see
/// `engine::pdf_worker::run_export_worker`) - unlike the rest of the app,
/// this parses untrusted PDF bytes directly, with none of the IPC-based
/// isolation `engine::pdf::PdfDocument` gives the main process.
pub(crate) fn render_document_to_pdf<W: std::io::Write + 'static>(doc: &Document, out: W) -> anyhow::Result<()> {
    let poppler_docs = doc
        .sources()
        .map(|src| {
            let bytes = gtk::glib::Bytes::from_owned(src.bytes.clone());
            poppler::Document::from_bytes(&bytes, None)
                .map_err(|e| anyhow::anyhow!("could not open embedded PDF {}: {e}", src.name))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let first = doc.pages.first().ok_or_else(|| anyhow::anyhow!("document has no pages"))?;
    let surface = cairo::PdfSurface::for_stream(first.width, first.height, std::io::BufWriter::new(out))?;

    for (i, page) in doc.pages.iter().enumerate() {
        if i > 0 {
            surface.set_size(page.width, page.height)?;
        }
        let c = cairo::Context::new(&surface)?;
        match &page.kind {
            PageKind::Pdf { page_index, source, turns } => {
                // poppler draws no page background, so lay down white first.
                c.set_source_rgb(1.0, 1.0, 1.0);
                c.paint()?;
                if let Some(poppler_page) = poppler_docs.get(*source).and_then(|d| d.page(*page_index as i32)) {
                    let (bx, by, bw, bh) = page.background_rect();
                    c.save()?;
                    c.translate(bx, by);
                    turn_context(&c, *turns, bw, bh);
                    poppler_page.render(&c);
                    c.restore()?;
                }
            }
            PageKind::Blank { color, pattern, pattern_spacing } => {
                let Color { r, g, b, a } = *color;
                c.set_source_rgba(r, g, b, a);
                c.paint()?;
                draw_page_pattern(&c, *pattern, *pattern_spacing, page.width, page.height);
            }
        }
        // Hidden layers stay out of the PDF.
        for (_, annotation) in painted(&doc.layers, &page.annotations) {
            draw_annotation(&c, &annotation.kind);
        }
        c.show_page()?;
    }

    let out = surface.finish_output_stream().map_err(|e| anyhow::anyhow!("writing the PDF failed: {}", e.error))?;
    if let Ok(mut out) = out.downcast::<std::io::BufWriter<W>>() {
        std::io::Write::flush(&mut *out).map_err(|e| anyhow::anyhow!("writing the PDF failed: {e}"))?;
    }
    Ok(())
}

/// Draws glyphs (each with its own style: color, font, highlight, weight, decoration),
/// honoring newlines. Context in page-point space.
/// Renders one glyph at `(gx, line_top)` (highlight, color, underline/
/// strikethrough) and returns its advance width.
fn draw_one_glyph(c: &cairo::Context, gx: f64, line_top: f64, ascent: f64, line_height: f64, size: f64, g: &Glyph) -> f64 {
    apply_glyph_font(c, size, &g.style);
    let adv = fonts::advance(c, g.ch.encode_utf8(&mut [0; 4]));

    if let Some(h) = g.style.highlight {
        c.set_source_rgba(h.r, h.g, h.b, h.a);
        c.rectangle(gx, line_top, adv, line_height);
        let _ = c.fill();
    }

    let baseline = line_top + ascent;
    let Color { r, g: gg, b, a } = g.style.color;
    c.set_source_rgba(r, gg, b, a);
    c.move_to(gx, baseline);
    fonts::show(c, g.ch.encode_utf8(&mut [0; 4]));

    if g.style.underline || g.style.strikethrough {
        c.set_line_width((size * 0.06).max(0.5));
        if g.style.underline {
            let uy = baseline + size * 0.12;
            c.move_to(gx, uy);
            c.line_to(gx + adv, uy);
            let _ = c.stroke();
        }
        if g.style.strikethrough {
            let sy = baseline - ascent * 0.32;
            c.move_to(gx, sy);
            c.line_to(gx + adv, sy);
            let _ = c.stroke();
        }
    }
    adv
}

/// Draws glyphs where `l` (their layout) puts them, wrapped lines included.
fn draw_laid_out_glyphs(c: &cairo::Context, x: f64, y: f64, size: f64, glyphs: &[Glyph], l: &TextLayout) {
    let (ascent, line_height) = line_metrics(c, size);
    for (g, &(gx, line)) in glyphs.iter().zip(&l.positions) {
        if g.ch != '\n' {
            draw_one_glyph(c, x + gx, y + line as f64 * line_height, ascent, line_height, size, g);
        }
    }
}

/// If a formula (`$...$` or `$$...$$`, on one line) starts at `start` of
/// the text whose characters `at` gives: where its source is, and where
/// the text goes on after it.
///
/// A `$` can be a price as well, so the signs have to sit right: both
/// against the formula, or both with a space to it. "5$ to 10$" is none,
/// nor is "5 $ to 10 $", where a number comes before the first sign.
fn math_span(at: impl Fn(usize) -> Option<char>, start: usize) -> Option<(std::ops::Range<usize>, usize)> {
    if at(start) != Some('$') {
        return None;
    }
    let sign = |i: usize| at(i) == Some('$');
    let space = |i: usize| at(i).is_some_and(|ch| ch.is_whitespace());
    let digit = |i: usize| at(i).is_some_and(|ch| ch.is_ascii_digit());
    if sign(start + 1) {
        let from = start + 2;
        let to = (from..).take_while(|&i| at(i).is_some_and(|ch| ch != '\n')).find(|&i| sign(i) && sign(i + 1))?;
        return (to > from).then_some((from..to, to + 2));
    }
    let from = start + 1;
    let to = (from..).take_while(|&i| at(i).is_some_and(|ch| ch != '\n')).find(|&i| sign(i))?;
    let spaced = space(from);
    if to == from || space(to - 1) != spaced {
        return None;
    }
    let price = if spaced {
        let before = (0..start).rev().find(|&i| !space(i));
        let after = (to + 1..).find(|&i| !space(i));
        before.is_some_and(digit) || after.is_some_and(digit)
    } else {
        digit(to + 1)
    };
    (!price).then_some((from..to, to + 1))
}

/// The formula starting at `glyphs[start]`, if there is one (see
/// `math_span`): its source, and how many glyphs it takes up with its
/// signs. Any other `$` just shows as one.
fn read_math_span(glyphs: &[Glyph], start: usize) -> Option<(String, usize)> {
    let (source, end) = math_span(|i| glyphs.get(i).map(|g| g.ch), start)?;
    Some((glyphs[source].iter().map(|g| g.ch).collect(), end - start))
}

/// The formulas on a line of a text box: where each starts, how many
/// glyphs it takes up, and it arranged; and how much further than the text
/// they reach up and down.
#[derive(Default)]
struct LineFormulas {
    found: VecDeque<(usize, usize, Formula)>,
    beyond: (f64, f64),
}

/// The formulas on the line that starts at `glyphs[start]`.
fn line_formulas(c: &cairo::Context, glyphs: &[Glyph], start: usize, size: f64) -> LineFormulas {
    let mut line = LineFormulas::default();
    let mut i = start;
    while i < glyphs.len() && glyphs[i].ch != '\n' {
        if let Some((source, consumed)) = read_math_span(glyphs, i) {
            let formula = Formula::new(c, &source, size);
            let (up, down) = formula.beyond_line(c, size);
            line.beyond = (line.beyond.0.max(up), line.beyond.1.max(down));
            line.found.push_back((i, consumed, formula));
            i += consumed;
        } else {
            i += 1;
        }
    }
    line
}

/// Lays out (and, if `draw`, paints) glyphs with `$...$`/`$$...$$` spans
/// rendered via the same math engine Markdown boxes use (uniformly italic,
/// ignoring per-glyph style within the span) instead of as literal
/// characters. Returns the box (width, height) - shared by measurement
/// (`measure_glyphs_with_math`, feeding `annotation_bounds`) and the final,
/// non-editing render (`draw_annotation`) via the `draw` flag, so the two can
/// never disagree. While actively editing, `draw_glyphs`/`layout`/
/// `measure_glyphs` are used instead, unchanged: the raw `$...$` source shows
/// as plain text, so it stays directly editable (matching Markdown boxes).
fn layout_and_draw_glyphs_with_math(c: &cairo::Context, x: f64, y: f64, size: f64, glyphs: &[Glyph], draw: bool) -> (f64, f64) {
    let (ascent, line_height) = line_metrics(c, size);
    let mut gx = x;
    let mut line_top = y;
    let mut max_width = 0.0_f64;
    // How much further than its text the *current* line's formulas reach: a
    // fraction pushes its line down, below the one before, and the next line
    // too (and grows the box's returned height if it's on the last line).
    let mut formulas = line_formulas(c, glyphs, 0, size);
    let (mut line_extra_ascent, mut line_extra_descent) = formulas.beyond;
    line_top += line_extra_ascent;
    let mut i = 0;
    while i < glyphs.len() {
        if glyphs[i].ch == '\n' {
            max_width = max_width.max(gx - x);
            i += 1;
            line_top += line_height + line_extra_descent;
            formulas = line_formulas(c, glyphs, i, size);
            (line_extra_ascent, line_extra_descent) = formulas.beyond;
            line_top += line_extra_ascent;
            gx = x;
            continue;
        }
        if formulas.found.front().is_some_and(|(at, ..)| *at == i)
            && let Some((_, consumed, formula)) = formulas.found.pop_front()
        {
            if draw {
                // Formulas have no color of their own: the "$"'s, or a box of
                // nothing else would be painted in the paper's.
                let Color { r, g: gg, b, a } = glyphs[i].style.color;
                c.set_source_rgba(r, gg, b, a);
                formula.paint(c, gx, line_top + ascent);
            }
            gx += formula.width;
            i += consumed;
            continue;
        }
        if draw {
            gx += draw_one_glyph(c, gx, line_top, ascent, line_height, size, &glyphs[i]);
        } else {
            apply_glyph_font(c, size, &glyphs[i].style);
            gx += fonts::advance(c, glyphs[i].ch.encode_utf8(&mut [0; 4]));
        }
        i += 1;
    }
    max_width = max_width.max(gx - x);
    let total_height = (line_top - y) + line_height + line_extra_descent;
    (max_width.max(MIN_BOX_WIDTH), total_height)
}

fn draw_glyphs_with_math(c: &cairo::Context, x: f64, y: f64, size: f64, glyphs: &[Glyph]) {
    let _ = layout_and_draw_glyphs_with_math(c, x, y, size, glyphs, true);
}

fn measure_glyphs_with_math(size: f64, glyphs: &[Glyph]) -> (f64, f64) {
    with_scratch(|c| layout_and_draw_glyphs_with_math(c, 0.0, 0.0, size, glyphs, false), (MIN_BOX_WIDTH, size))
}

// --- Markdown rendering ------------------------------------------------
//
// A small, self-contained Markdown (via pulldown-cmark) + best-effort LaTeX
// math subset renderer. It deliberately does not reuse the Glyph/TextStyle
// pipeline used for Text boxes: Markdown needs block layout (headings of
// different sizes, lists, code, rules) that a single-size styled-run box
// was never designed for. Lines never word-wrap, matching every other box in
// this app; a bare newline inside a paragraph is treated as a hard line
// break (Enter = new line), not CommonMark's "soft break = space" - this is
// a typed note box, not a static-site renderer.

fn select_font(c: &cairo::Context, bold: bool, italic: bool, mono: bool) {
    let family = if mono { "Monospace" } else { "Sans" };
    let slant = if italic { cairo::FontSlant::Italic } else { cairo::FontSlant::Normal };
    let weight = if bold { cairo::FontWeight::Bold } else { cairo::FontWeight::Normal };
    c.select_font_face(system_family(family), slant, weight);
}

fn measure_text(c: &cairo::Context, text: &str, size: f64, bold: bool, italic: bool, mono: bool) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    select_font(c, bold, italic, mono);
    c.set_font_size(size);
    fonts::advance(c, text)
}

fn draw_text_run(c: &cairo::Context, x: f64, baseline_y: f64, text: &str, size: f64, bold: bool, italic: bool, mono: bool) {
    if text.is_empty() {
        return;
    }
    select_font(c, bold, italic, mono);
    c.set_font_size(size);
    c.move_to(x, baseline_y);
    fonts::show(c, text);
}

/// The color of quoted lines in a Markdown box, their bars included.
const QUOTE_TEXT: (f64, f64, f64) = (0.4, 0.4, 0.43);

fn heading_scale(level: HeadingLevel) -> f64 {
    match level {
        HeadingLevel::H1 => 2.0,
        HeadingLevel::H2 => 1.6,
        HeadingLevel::H3 => 1.3,
        HeadingLevel::H4 => 1.15,
        HeadingLevel::H5 => 1.05,
        HeadingLevel::H6 => 1.0,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct MdRun {
    text: String,
    bold: bool,
    italic: bool,
    mono: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum MdPiece {
    Run(MdRun),
    /// LaTeX source between `$...$`/`$$...$$` (see `ui::math`).
    Math(String),
}

#[derive(Clone, Debug, PartialEq)]
struct MdLine {
    prefix: Option<String>,
    indent: usize,
    /// How many quotes (`>`) deep the line is.
    quote: usize,
    pieces: Vec<MdPiece>,
    size_scale: f64,
    rule: bool,
}

impl MdLine {
    fn empty(size_scale: f64) -> Self {
        Self { prefix: None, indent: 0, quote: 0, pieces: Vec::new(), size_scale, rule: false }
    }

    fn is_empty(&self) -> bool {
        self.prefix.is_none() && self.pieces.is_empty() && !self.rule
    }
}

enum MathSplit {
    Plain(String),
    Math(String),
}

/// Splits `text` on the formulas in it (see `math_span`).
fn split_math(text: &str) -> Vec<MathSplit> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some((source, end)) = math_span(|i| chars.get(i).copied(), i) {
            if !plain.is_empty() {
                out.push(MathSplit::Plain(std::mem::take(&mut plain)));
            }
            out.push(MathSplit::Math(chars[source].iter().collect()));
            i = end;
        } else {
            plain.push(chars[i]);
            i += 1;
        }
    }
    if !plain.is_empty() {
        out.push(MathSplit::Plain(plain));
    }
    out
}

/// Splits `text` on inline math and appends the resulting plain-text run(s)
/// and math piece(s) to `cur`. Code (`mono`) stays as it is.
fn push_md_pieces(cur: &mut MdLine, text: &str, bold: bool, italic: bool, mono: bool) {
    if mono {
        cur.pieces.push(MdPiece::Run(MdRun { text: text.to_string(), bold, italic, mono }));
        return;
    }
    for piece in split_math(text) {
        match piece {
            MathSplit::Plain(t) => {
                if !t.is_empty() {
                    cur.pieces.push(MdPiece::Run(MdRun { text: t, bold, italic, mono }));
                }
            }
            MathSplit::Math(expr) => cur.pieces.push(MdPiece::Math(expr)),
        }
    }
}

/// Parses Markdown source into simple, layout-ready lines. Headings scale the
/// line's font size; bold/italic/code map to per-run flags; list items get a
/// bullet/number prefix; `$...$` spans are pulled out as raw math expressions
/// to be typeset separately (see `ui::math`).
fn parse_markdown_lines(source: &str) -> Vec<MdLine> {
    let mut lines = Vec::new();
    let mut cur = MdLine::empty(1.0);
    let mut bold = 0usize;
    let mut italic = 0usize;
    let mut code = 0usize;
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    let mut heading = 1.0_f64;
    // Headings are bold as well as bigger (H6 is only bold).
    let mut in_heading = false;
    let mut quote = 0usize;

    let push_line = |cur: &mut MdLine, lines: &mut Vec<MdLine>, scale: f64| {
        if !cur.is_empty() {
            lines.push(std::mem::replace(cur, MdLine::empty(scale)));
        } else {
            cur.size_scale = scale;
        }
    };

    // Markdown reads formulas itself, before it takes a `\,` in them for an
    // escaped comma or a `_` for emphasis.
    for event in TextMergeStream::new(Parser::new_ext(source, Options::ENABLE_MATH)) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                push_line(&mut cur, &mut lines, heading);
                heading = heading_scale(level);
                cur.size_scale = heading;
                in_heading = true;
            }
            Event::End(TagEnd::Heading(_)) => {
                push_line(&mut cur, &mut lines, 1.0);
                heading = 1.0;
                in_heading = false;
            }
            Event::Start(Tag::Paragraph) => push_line(&mut cur, &mut lines, heading),
            Event::End(TagEnd::Paragraph) => push_line(&mut cur, &mut lines, heading),
            Event::Start(Tag::Strong) => bold += 1,
            Event::End(TagEnd::Strong) => bold = bold.saturating_sub(1),
            Event::Start(Tag::Emphasis) => italic += 1,
            Event::End(TagEnd::Emphasis) => italic = italic.saturating_sub(1),
            Event::Start(Tag::List(start)) => list_stack.push(start),
            Event::End(TagEnd::List(_)) => {
                list_stack.pop();
            }
            Event::Start(Tag::Item) => {
                push_line(&mut cur, &mut lines, heading);
                cur.indent = list_stack.len().saturating_sub(1);
                cur.prefix = Some(match list_stack.last_mut() {
                    Some(Some(n)) => {
                        let s = format!("{n}.");
                        *n += 1;
                        s
                    }
                    _ => "\u{2022}".to_string(),
                });
            }
            Event::End(TagEnd::Item) => push_line(&mut cur, &mut lines, heading),
            Event::Start(Tag::CodeBlock(_)) => {
                push_line(&mut cur, &mut lines, heading);
                code += 1;
            }
            Event::End(TagEnd::CodeBlock) => {
                push_line(&mut cur, &mut lines, heading);
                code = code.saturating_sub(1);
            }
            Event::Start(Tag::BlockQuote(_)) => {
                push_line(&mut cur, &mut lines, heading);
                quote += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                push_line(&mut cur, &mut lines, heading);
                quote = quote.saturating_sub(1);
            }
            Event::Rule => {
                push_line(&mut cur, &mut lines, heading);
                cur.rule = true;
                push_line(&mut cur, &mut lines, heading);
            }
            Event::SoftBreak | Event::HardBreak => push_line(&mut cur, &mut lines, heading),
            Event::InlineMath(expr) => cur.pieces.push(MdPiece::Math(expr.to_string())),
            Event::DisplayMath(expr) => cur.pieces.push(MdPiece::Math(expr.replace('\n', " "))),
            // A code block comes in one piece, its last line ended too.
            Event::Text(text) if code > 0 => {
                for (i, line) in text.trim_end_matches('\n').split('\n').enumerate() {
                    if i > 0 {
                        push_line(&mut cur, &mut lines, heading);
                        cur.quote = quote;
                    }
                    // An empty line would be left out.
                    let line = if line.is_empty() { " " } else { line };
                    push_md_pieces(&mut cur, line, false, false, true);
                }
            }
            Event::Text(text) => push_md_pieces(&mut cur, &text, bold > 0 || in_heading, italic > 0, false),
            Event::Code(text) => push_md_pieces(&mut cur, &text, bold > 0 || in_heading, italic > 0, true),
            _ => {}
        }
        // A line belongs to the quotes open where it starts.
        if cur.pieces.is_empty() && !cur.rule {
            cur.quote = quote;
        }
    }
    push_line(&mut cur, &mut lines, heading);
    lines
}

/// Lays out a Markdown box's lines starting at page-local `(x, y)`
/// (top-left), optionally painting them, and returns the box's total (width,
/// height). Shared by both measurement (`annotation_bounds`) and rendering
/// (`draw_annotation`) via the `draw` flag, so the two can never disagree.
fn layout_and_draw_markdown(c: &cairo::Context, x: f64, y: f64, base_size: f64, source: &str, draw: bool) -> (f64, f64) {
    if draw {
        // Nothing else in this function sets a color, so this covers every
        // text run, rule, and fraction bar drawn below.
        c.set_source_rgba(0.0, 0.0, 0.0, 1.0);
    }
    let lines = parse_markdown_lines(source);
    let (_, base_line_height) = line_metrics(c, base_size);

    let mut cursor_y = y;
    let mut max_width = 0.0_f64;

    for line in &lines {
        let size = base_size * line.size_scale;
        let (ascent, line_height) = line_metrics(c, size);

        if line.rule {
            if draw {
                c.set_line_width(1.0);
                c.move_to(x, cursor_y + line_height / 2.0);
                c.line_to(x + max_width.max(base_size * 10.0), cursor_y + line_height / 2.0);
                let _ = c.stroke();
            }
            cursor_y += line_height;
            continue;
        }

        let indent = (line.quote + line.indent) as f64 * base_size * 1.2;
        let mut content_x = x + indent;
        if draw && line.quote > 0 {
            c.set_source_rgba(QUOTE_TEXT.0, QUOTE_TEXT.1, QUOTE_TEXT.2, 1.0);
        }

        let prefix_x = content_x;
        if let Some(prefix) = &line.prefix {
            content_x += measure_text(c, prefix, size, false, false, false) + base_size * 0.3;
        }

        // Measured first: tall math moves the line's baseline down.
        let mut extra_ascent = 0.0_f64;
        let mut extra_descent = 0.0_f64;
        let mut probe_x = content_x;
        let mut formulas = Vec::new();
        for piece in &line.pieces {
            match piece {
                MdPiece::Run(r) => probe_x += measure_text(c, &r.text, size, r.bold, r.italic, r.mono),
                MdPiece::Math(expr) => {
                    let formula = Formula::new(c, expr, size);
                    let (ea, ed) = formula.beyond_line(c, size);
                    probe_x += formula.width;
                    formulas.push(formula);
                    extra_ascent = extra_ascent.max(ea);
                    extra_descent = extra_descent.max(ed);
                }
            }
        }
        max_width = max_width.max(probe_x - x);

        if draw {
            let baseline = cursor_y + extra_ascent + ascent;
            if let Some(prefix) = &line.prefix {
                draw_text_run(c, prefix_x, baseline, prefix, size, false, false, false);
            }
            let mut dx = content_x;
            let mut formulas = formulas.iter();
            for piece in &line.pieces {
                match piece {
                    MdPiece::Run(r) => {
                        draw_text_run(c, dx, baseline, &r.text, size, r.bold, r.italic, r.mono);
                        dx += measure_text(c, &r.text, size, r.bold, r.italic, r.mono);
                    }
                    MdPiece::Math(_) => {
                        if let Some(formula) = formulas.next() {
                            formula.paint(c, dx, baseline);
                            dx += formula.width;
                        }
                    }
                }
            }
        }

        let height = line_height + extra_ascent + extra_descent;
        // A quote's bar runs down its lines' left edge, one per level.
        if draw && line.quote > 0 {
            c.set_line_width((base_size * 0.15).max(1.0));
            for level in 0..line.quote {
                let bar_x = x + level as f64 * base_size * 1.2 + base_size * 0.3;
                c.move_to(bar_x, cursor_y);
                c.line_to(bar_x, cursor_y + height);
            }
            let _ = c.stroke();
            c.set_source_rgba(0.0, 0.0, 0.0, 1.0);
        }
        cursor_y += height;
    }

    ((max_width).max(base_size * 2.0), (cursor_y - y).max(base_line_height))
}

fn measure_markdown(size: f64, source: &str) -> (f64, f64) {
    with_scratch(|c| layout_and_draw_markdown(c, 0.0, 0.0, size, source, false), (MIN_BOX_WIDTH, size))
}

// --- end Markdown rendering ---------------------------------------------

/// Lays out (and, if `draw`, paints) a dedicated LaTeX box: each line of
/// `source` (see `formula_lines`) is a full math expression (no `$...$`
/// wrapper needed - the whole box is math mode), stacked vertically.
fn layout_and_draw_latex(c: &cairo::Context, x: f64, y: f64, size: f64, source: &str, draw: bool) -> (f64, f64) {
    if draw {
        c.set_source_rgba(0.0, 0.0, 0.0, 1.0);
    }
    let (ascent, line_height) = line_metrics(c, size);
    let mut cursor_y = y;
    let mut max_width = 0.0_f64;
    for line in formula_lines(source) {
        let formula = Formula::new(c, &line, size);
        let (ea, ed) = formula.beyond_line(c, size);
        if draw {
            formula.paint(c, x, cursor_y + ea + ascent);
        }
        max_width = max_width.max(formula.width);
        cursor_y += line_height + ea + ed;
    }
    (max_width.max(MIN_BOX_WIDTH), (cursor_y - y).max(line_height))
}

fn measure_latex(size: f64, source: &str) -> (f64, f64) {
    with_scratch(|c| layout_and_draw_latex(c, 0.0, 0.0, size, source, false), (MIN_BOX_WIDTH, size))
}

/// Dispatches an annotation to its renderer. Context in page-point space.
fn draw_annotation(c: &cairo::Context, kind: &AnnotationKind) {
    match kind {
        AnnotationKind::Text(t) => draw_glyphs_with_math(c, t.x, t.y, t.size, &ann_glyphs(t)),
        AnnotationKind::Stroke(s) => {
            draw_stroke(c, Joined::one(&s.points), Joined::one(&s.pressures), s.color, s.width, s.dash, s.dash_start)
        }
        AnnotationKind::Shape(s) => draw_shape(c, s),
        AnnotationKind::Markdown(m) => {
            let _ = layout_and_draw_markdown(c, m.x, m.y, m.size, &m.source, true);
        }
        AnnotationKind::Latex(l) => {
            let _ = layout_and_draw_latex(c, l.x, l.y, l.size, &l.source, true);
        }
        AnnotationKind::Image(img) => draw_image(c, img),
    }
}

/// How much memory decoded pictures may take before the least recently
/// drawn are let go.
const PICTURE_CACHE_BYTES: usize = 128 << 20;

/// A picture decoded for drawing, at its full size divided by `shrink`
/// (a power of two).
struct DecodedPicture {
    /// The picture's bytes, held weakly: while held, their address can't
    /// be reused by another picture, so it is a safe key.
    source: std::sync::Weak<[u8]>,
    shrink: u32,
    /// `None` if the bytes don't decode.
    surface: Option<cairo::ImageSurface>,
    last_used: u64,
}

impl DecodedPicture {
    fn bytes(&self) -> usize {
        self.surface.as_ref().map_or(0, |s| s.stride() as usize * s.height() as usize)
    }
}

/// Decoded pictures, by the address of their bytes. A picture is decoded
/// straight to about the size it is drawn at (halving its full size as
/// often as that allows), so a big photo shown small costs little memory
/// and draws fast; drawn bigger later, it is decoded again larger.
#[derive(Default)]
struct PictureCache {
    pictures: HashMap<usize, DecodedPicture>,
    clock: u64,
}

impl PictureCache {
    /// The picture in `bytes` decoded at least `need` times its full size
    /// (1 or more: full size), and how many times it is shrunk.
    fn get(&mut self, bytes: &std::sync::Arc<[u8]>, need: f64) -> Option<(cairo::ImageSurface, u32)> {
        // The most a picture may be shrunk and still be sharp at `need`.
        let mut shrink = 1u32;
        while shrink < 64 && need * (shrink * 2) as f64 <= 1.0 {
            shrink *= 2;
        }
        self.clock += 1;
        let key = bytes.as_ptr() as usize;
        let alive = |entry: &DecodedPicture| entry.source.upgrade().is_some_and(|b| std::sync::Arc::ptr_eq(&b, bytes));
        if let Some(entry) = self.pictures.get_mut(&key).filter(|entry| alive(entry))
            && (entry.shrink <= shrink || entry.surface.is_none())
        {
            entry.last_used = self.clock;
            return entry.surface.clone().map(|surface| (surface, entry.shrink));
        }
        let elsewhere = DECODER.with(|decoder| decoder.borrow().as_ref().map(|decode| decode(bytes)));
        // Decoded elsewhere it comes at full size.
        let shrink = if elsewhere.is_some() { 1 } else { shrink };
        let surface = elsewhere.unwrap_or_else(|| decode_picture(bytes, shrink));
        if surface.is_none() {
            eprintln!("failed to decode embedded image ({} bytes)", bytes.len());
        }
        let entry = DecodedPicture { source: std::sync::Arc::downgrade(bytes), shrink, surface, last_used: self.clock };
        let found = entry.surface.clone().map(|surface| (surface, shrink));
        self.pictures.insert(key, entry);
        self.trim();
        found
    }

    /// Lets go of pictures that are gone, then of the least recently drawn
    /// until the rest fit in `PICTURE_CACHE_BYTES`.
    fn trim(&mut self) {
        self.pictures.retain(|_, entry| entry.source.strong_count() > 0);
        let mut total: usize = self.pictures.values().map(DecodedPicture::bytes).sum();
        while total > PICTURE_CACHE_BYTES && self.pictures.len() > 1 {
            let Some((&oldest, _)) = self.pictures.iter().min_by_key(|(_, entry)| entry.last_used) else {
                break;
            };
            if let Some(entry) = self.pictures.remove(&oldest) {
                total -= entry.bytes();
            }
        }
    }
}

thread_local! {
    static PICTURES: RefCell<PictureCache> = RefCell::new(PictureCache::default());
    static DECODER: RefCell<Option<Box<Decoder>>> = const { RefCell::new(None) };
}

type Decoder = dyn Fn(&std::sync::Arc<[u8]>) -> Option<cairo::ImageSurface>;

/// Has this thread's pictures decoded by `decode` (at full size) from now
/// on, for the export worker, which can't do it itself.
pub(crate) fn decode_pictures_with(decode: impl Fn(&std::sync::Arc<[u8]>) -> Option<cairo::ImageSurface> + 'static) {
    DECODER.with(|decoder| *decoder.borrow_mut() = Some(Box::new(decode)));
}

/// Decodes `bytes` at its full size divided by `shrink`, into a surface
/// cairo can draw directly.
pub(crate) fn decode_picture(bytes: &[u8], shrink: u32) -> Option<cairo::ImageSurface> {
    use gtk::gdk::prelude::GdkCairoContextExt;
    use gtk::gdk_pixbuf::PixbufLoader;
    let loader = PixbufLoader::new();
    loader.connect_size_prepared(move |loader, w, h| {
        if shrink > 1 {
            let s = shrink as i32;
            loader.set_size((w / s).max(1), (h / s).max(1));
        }
    });
    feed_picture(&loader, bytes)?;
    let pixbuf = loader.pixbuf()?;
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, pixbuf.width(), pixbuf.height()).ok()?;
    {
        let c = cairo::Context::new(&surface).ok()?;
        c.set_source_pixbuf(&pixbuf, 0.0, 0.0);
        c.paint().ok()?;
    }
    surface.flush();
    Some(surface)
}

/// The full size (pixels) of the picture in `bytes`, if it decodes.
fn picture_size(bytes: &[u8]) -> Option<(i32, i32)> {
    use gtk::gdk_pixbuf::PixbufLoader;
    let size = Rc::new(Cell::new(None));
    let loader = PixbufLoader::new();
    {
        let size = size.clone();
        // Only the size is wanted: decode as small as the loader allows.
        loader.connect_size_prepared(move |loader, w, h| {
            size.set(Some((w, h)));
            loader.set_size((w / 64).max(1), (h / 64).max(1));
        });
    }
    feed_picture(&loader, bytes)?;
    loader.pixbuf()?;
    size.get()
}

/// Pictures with more pixels than this aren't decoded: a small file can
/// claim to be so big that decoding it takes all memory there is.
const MAX_PICTURE_PIXELS: i64 = 250_000_000;

/// Decodes `bytes` with `loader`, bit by bit, so that a picture which says
/// it is too big (`MAX_PICTURE_PIXELS`) is given up on before its pixels.
fn feed_picture(loader: &gtk::gdk_pixbuf::PixbufLoader, bytes: &[u8]) -> Option<()> {
    let too_big = Rc::new(Cell::new(false));
    {
        let too_big = too_big.clone();
        loader.connect_size_prepared(move |loader, w, h| {
            if i64::from(w) * i64::from(h) > MAX_PICTURE_PIXELS {
                too_big.set(true);
                loader.set_size(1, 1);
            }
        });
    }
    for part in bytes.chunks(1 << 16) {
        if loader.write(part).is_err() || too_big.get() {
            loader.close().ok();
            return None;
        }
    }
    loader.close().ok()?;
    (!too_big.get()).then_some(())
}

fn draw_image(c: &cairo::Context, img: &ImageAnnotation) {
    // The part shown, as fractions of the whole picture.
    let (cx, cy, cw, ch) = img.crop.unwrap_or((0.0, 0.0, 1.0, 1.0));
    if cw <= 0.0 || ch <= 0.0 || img.width <= 0.0 || img.height <= 0.0 {
        return;
    }
    // How big the whole picture comes out on the target, in its pixels...
    let (dw, dh) = c.user_to_device_distance(img.width / cw, img.height / ch).unwrap_or((img.width, img.height));
    let (dw, dh) = (dw.abs(), dh.abs());
    // ...except in an exported PDF, which keeps pictures at full size.
    let vector = matches!(c.target().type_(), cairo::SurfaceType::Pdf | cairo::SurfaceType::Svg | cairo::SurfaceType::Ps);
    let decoded = PICTURES.with(|pictures| {
        let mut pictures = pictures.borrow_mut();
        // The share of its full size the picture is drawn at.
        let need = if vector {
            1.0
        } else {
            picture_size_hint(&img.bytes).map_or(1.0, |(w, h)| (dw / w as f64).max(dh / h as f64))
        };
        pictures.get(&img.bytes, need)
    });
    let Some((surface, _)) = decoded else {
        // Undecodable bytes: draw a crossed placeholder box instead of nothing,
        // so the annotation stays visible/selectable.
        c.set_source_rgba(0.5, 0.5, 0.5, 0.6);
        c.set_line_width(1.0);
        c.rectangle(img.x, img.y, img.width, img.height);
        c.move_to(img.x, img.y);
        c.line_to(img.x + img.width, img.y + img.height);
        let _ = c.stroke();
        return;
    };
    let (nw, nh) = (surface.width() as f64, surface.height() as f64);
    let (sx, sy, sw, sh) = (cx * nw, cy * nh, cw * nw, ch * nh);
    let _ = c.save();
    if img.crop.is_some() {
        c.rectangle(img.x, img.y, img.width, img.height);
        c.clip();
    }
    c.translate(img.x, img.y);
    c.scale(img.width / sw, img.height / sh);
    c.translate(-sx, -sy);
    let _ = c.set_source_surface(&surface, 0.0, 0.0);
    let _ = c.paint();
    let _ = c.restore();
}

/// A picture's bytes (held weakly, see `DecodedPicture`) and full size.
type PictureSize = (std::sync::Weak<[u8]>, Option<(i32, i32)>);

/// The full size of the picture in `bytes`, remembered per picture.
fn picture_size_hint(bytes: &std::sync::Arc<[u8]>) -> Option<(i32, i32)> {
    thread_local! {
        static SIZES: RefCell<HashMap<usize, PictureSize>> = RefCell::new(HashMap::new());
    }
    SIZES.with(|sizes| {
        let mut sizes = sizes.borrow_mut();
        let key = bytes.as_ptr() as usize;
        if let Some((source, size)) = sizes.get(&key)
            && source.upgrade().is_some_and(|b| std::sync::Arc::ptr_eq(&b, bytes))
        {
            return *size;
        }
        sizes.retain(|_, (source, _)| source.strong_count() > 0);
        let size = picture_size(bytes);
        sizes.insert(key, (std::sync::Arc::downgrade(bytes), size));
        size
    })
}

/// Whether something is off its page right now: being typed in, dragged or
/// cropped.
fn anything_lifted(st: &State) -> bool {
    st.crop.is_some()
        || st.editing.is_some()
        || st.dragging.is_some()
        || matches!(st.lasso_op, Some(LassoOp::Move { .. } | LassoOp::Scale { .. }))
}

/// The open document with everything that is off its page meanwhile (see
/// `anything_lifted`) in place, as it would be if that ended now; a crop
/// that isn't done yet leaves its picture as it was.
fn whole_document(st: &State) -> Option<Document> {
    let mut doc = st.doc.clone()?;
    if let Some(op) = &st.crop
        && let Some(page) = doc.pages.get_mut(op.page)
    {
        put_back(&mut page.annotations, [(op.index, op.annotation.clone())]);
    }
    if let Some(ed) = &st.editing
        && let Some(page) = doc.pages.get_mut(ed.page)
    {
        ed.put_on(page);
    }
    if let Some(ds) = &st.dragging
        && let Some(page) = doc.pages.get_mut(ds.page)
    {
        put_back(&mut page.annotations, [(ds.index, ds.annotation.clone())]);
    }
    if let Some(LassoOp::Move { page, lifted, at, .. } | LassoOp::Scale { page, lifted, at, .. }) = &st.lasso_op
        && let Some(page) = doc.pages.get_mut(*page)
    {
        put_back(&mut page.annotations, at.iter().copied().zip(lifted.iter().cloned()));
    }
    Some(doc)
}

/// Puts annotations back where they were lifted from: each with the index
/// it had, in rising order.
fn put_back(annotations: &mut Vec<Annotation>, lifted: impl IntoIterator<Item = (usize, Annotation)>) {
    for (index, annotation) in lifted {
        annotations.insert(index.min(annotations.len()), annotation);
    }
}

/// Takes what is no longer on its page out of the selection.
fn keep_selected(selected: &mut Option<(usize, Vec<Uuid>)>, pages: &[SharedPage]) {
    if let Some((page, ids)) = selected {
        ids.retain(|id| pages.get(*page).is_some_and(|p| p.annotations.iter().any(|a| a.id == *id)));
        if ids.is_empty() {
            *selected = None;
        }
    }
}

/// Removes and returns the annotation at `(page, index)`, or `None` if either
/// index is out of range (or there's no open document).
fn remove_annotation_at(doc: &mut Option<Document>, page: usize, index: usize) -> Option<Annotation> {
    match doc.as_mut() {
        Some(doc) if page < doc.pages.len() && index < doc.pages[page].annotations.len() => {
            Some(doc.pages[page].annotations.remove(index))
        }
        _ => None,
    }
}

/// Bounding box (x, y, w, h) of an annotation in page-point space, regardless
/// of kind - used for selection frames and to clamp/anchor moves.
fn annotation_bounds(kind: &AnnotationKind) -> (f64, f64, f64, f64) {
    match kind {
        AnnotationKind::Text(t) => {
            let (w, h) = measure_glyphs_with_math(t.size, &ann_glyphs(t));
            (t.x, t.y, w, h)
        }
        AnnotationKind::Stroke(s) => bounds_of_points(&s.points),
        AnnotationKind::Shape(s) if s.shape == ShapeKind::Polygon => bounds_of_points(&polygon_corners(s)),
        AnnotationKind::Shape(s) => {
            (s.x0.min(s.x1), s.y0.min(s.y1), (s.x1 - s.x0).abs(), (s.y1 - s.y0).abs())
        }
        AnnotationKind::Markdown(m) => {
            let (w, h) = measure_markdown(m.size, &m.source);
            (m.x, m.y, w, h)
        }
        AnnotationKind::Latex(l) => {
            let (w, h) = measure_latex(l.size, &l.source);
            (l.x, l.y, w, h)
        }
        AnnotationKind::Image(img) => (img.x, img.y, img.width, img.height),
    }
}

/// Sets up `c` so that drawing an unturned page lands turned `turns`
/// quarter turns clockwise inside a (`w` x `h`) turned page.
fn turn_context(c: &cairo::Context, turns: usize, w: f64, h: f64) {
    match turns % 4 {
        1 => c.translate(w, 0.0),
        2 => c.translate(w, h),
        3 => c.translate(0.0, h),
        _ => return,
    }
    c.rotate((turns % 4) as f64 * std::f64::consts::FRAC_PI_2);
}

/// Where point `p` of an unturned page of size `unturned` lands once the
/// page is turned `turns` quarter turns clockwise.
fn turn_point(turns: usize, (w, h): (f64, f64), (x, y): (f64, f64)) -> (f64, f64) {
    match turns % 4 {
        1 => (h - y, x),
        2 => (w - x, h - y),
        3 => (y, w - x),
        _ => (x, y),
    }
}

/// `kind` on a (`w` x `h`) page turned a quarter turn: strokes and shapes
/// turn with it; text, formulas and pictures stay upright, their boxes
/// moved so their middle lands where the turned middle does.
fn rotate_annotation(kind: &AnnotationKind, clockwise: bool, w: f64, h: f64) -> AnnotationKind {
    let turns = if clockwise { 1 } else { 3 };
    let turn = |p: (f64, f64)| turn_point(turns, (w, h), p);
    match kind {
        AnnotationKind::Stroke(s) => {
            let mut s = s.clone();
            s.points = s.points.iter().map(|&p| turn(p)).collect();
            AnnotationKind::Stroke(s)
        }
        AnnotationKind::Shape(s) => {
            let mut s = s.clone();
            ((s.x0, s.y0), (s.x1, s.y1)) = (turn((s.x0, s.y0)), turn((s.x1, s.y1)));
            s.corners = s.corners.iter().map(|&p| turn(p)).collect();
            AnnotationKind::Shape(s)
        }
        _ => {
            let (x, y, bw, bh) = annotation_bounds(kind);
            let (cx, cy) = turn((x + bw / 2.0, y + bh / 2.0));
            translate_annotation(kind, cx - bw / 2.0 - x, cy - bh / 2.0 - y)
        }
    }
}

fn bounds_of_points(points: &[(f64, f64)]) -> (f64, f64, f64, f64) {
    let Some(&(fx, fy)) = points.first() else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (fx, fy, fx, fy);
    for &(x, y) in &points[1..] {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    (min_x, min_y, max_x - min_x, max_y - min_y)
}

/// Arrow keys pressed longer apart than this move the selection in separate
/// steps to undo.
const NUDGE_PAUSE: Duration = Duration::from_secs(1);

/// The way the arrow key `key` points.
fn arrow(key: gdk::Key) -> Option<(f64, f64)> {
    match key {
        gdk::Key::Left | gdk::Key::KP_Left => Some((-1.0, 0.0)),
        gdk::Key::Right | gdk::Key::KP_Right => Some((1.0, 0.0)),
        gdk::Key::Up | gdk::Key::KP_Up => Some((0.0, -1.0)),
        gdk::Key::Down | gdk::Key::KP_Down => Some((0.0, 1.0)),
        _ => None,
    }
}

/// How far objects with the `bounds` move when `wanted` to: not past the
/// edge of the `page`, but from beyond it back in.
fn nudge((x, y, w, h): (f64, f64, f64, f64), wanted: (f64, f64), page: (f64, f64)) -> (f64, f64) {
    let along = |at: f64, size: f64, by: f64, most: f64| {
        if by < 0.0 { by.max(-at).min(0.0) } else { by.min(most - size - at).max(0.0) }
    };
    (along(x, w, wanted.0, page.0), along(y, h, wanted.1, page.1))
}

/// How the clipboard names objects copied from a page (see `marks_to_bytes`).
const MARKS_MIME: &str = "application/x-inkpdf-marks";

/// `marks` for the clipboard: a `.inkpdf` document of one page with only
/// them on it.
fn marks_to_bytes(marks: Vec<Annotation>) -> anyhow::Result<Vec<u8>> {
    let mut doc = Document::new();
    doc.insert_blank_page(0, A4.0, A4.1, Color::WHITE, PagePattern::Plain, DEFAULT_PATTERN_SPACING);
    doc.pages[0].annotations = marks;
    storage::to_bytes(&doc)
}

fn marks_from_bytes(bytes: &[u8]) -> anyhow::Result<Vec<Annotation>> {
    Ok(storage::from_bytes(bytes)?.pages.into_iter().flat_map(|mut page| std::mem::take(&mut page.annotations)).collect())
}

async fn read_marks(clipboard: &gdk::Clipboard) -> anyhow::Result<Vec<Annotation>> {
    let (stream, _) = clipboard.read_future(&[MARKS_MIME], glib::Priority::DEFAULT).await?;
    let out = gio::MemoryOutputStream::new_resizable();
    let close = gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET;
    out.splice_future(&stream, close, glib::Priority::DEFAULT).await?;
    marks_from_bytes(&out.steal_as_bytes())
}

/// The text in `marks`, for apps that can't take the objects.
fn marks_text(marks: &[Annotation]) -> String {
    let texts = marks.iter().filter_map(|a| match &a.kind {
        AnnotationKind::Text(t) => Some(t.runs.iter().map(|run| run.text.as_str()).collect::<String>()),
        AnnotationKind::Markdown(m) => Some(m.source.clone()),
        AnnotationKind::Latex(l) => Some(l.source.clone()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

/// Where copies of objects go on a page.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// Where the originals are, or a little beside anything already there.
    Beside,
    /// The same, if that is in view; else in the middle of what is.
    InView,
    /// Around a point.
    Around((f64, f64)),
}

/// How far to move copies of objects with the bounds `copied` for `place`
/// on a page of `size` that has objects with the bounds `there`, and of
/// which `view` is in view. They stay on the page, as far as they fit, and
/// don't cover up the same objects.
fn shift_for(
    copied: &[(f64, f64, f64, f64)],
    there: &[(f64, f64, f64, f64)],
    size: (f64, f64),
    place: Place,
    view: Option<(f64, f64, f64, f64)>,
    grid: Option<SnapGrid>,
) -> (f64, f64) {
    const STEP: f64 = 12.0;
    let left = copied.iter().fold(f64::INFINITY, |v, b| v.min(b.0));
    let top = copied.iter().fold(f64::INFINITY, |v, b| v.min(b.1));
    let right = copied.iter().fold(f64::NEG_INFINITY, |v, b| v.max(b.0 + b.2));
    let bottom = copied.iter().fold(f64::NEG_INFINITY, |v, b| v.max(b.1 + b.3));
    let (w, h) = (right - left, bottom - top);
    let middle = (left + w / 2.0, top + h / 2.0);

    let around = match (place, view) {
        (Place::Around(point), _) => Some(point),
        (Place::InView, Some((x, y, vw, vh))) => {
            let seen = (x..=x + vw).contains(&middle.0) && (y..=y + vh).contains(&middle.1);
            (!seen).then_some((x + vw / 2.0, y + vh / 2.0))
        }
        _ => None,
    };
    let most = ((size.0 - w).max(0.0), (size.1 - h).max(0.0));
    let (mut x, mut y) = match around {
        None => (left, top),
        Some((px, py)) => {
            let (x, y) = (px - w / 2.0, py - h / 2.0);
            grid.map_or((x, y), |grid| (grid.coord(x, most.0), grid.coord(y, most.1)))
        }
    };
    // As far as the grid's lines are apart, so that what was on it stays so.
    let step = grid.map_or(STEP, |grid| {
        let size = grid.size.clamp(SnapGrid::MIN_SIZE, SnapGrid::MAX_SIZE);
        (STEP / size).round().max(1.0) * size
    });
    let same = |a: f64, b: f64| (a - b).abs() < 0.5;
    let covers = |x: f64, y: f64| {
        let (dx, dy) = (x - left, y - top);
        copied.iter().all(|b| {
            there.iter().any(|t| same(b.0 + dx, t.0) && same(b.1 + dy, t.1) && same(b.2, t.2) && same(b.3, t.3))
        })
    };
    (x, y) = (x.clamp(0.0, most.0), y.clamp(0.0, most.1));
    while covers(x, y) {
        let next = ((x + step).min(most.0), (y + step).min(most.1));
        if next == (x, y) {
            // In the corner: on top of it, then.
            break;
        }
        (x, y) = next;
    }
    (x - left, y - top)
}

/// Returns a copy of `kind` translated by `(dx, dy)` in page points.
fn translate_annotation(kind: &AnnotationKind, dx: f64, dy: f64) -> AnnotationKind {
    match kind {
        AnnotationKind::Text(t) => {
            let mut t = t.clone();
            t.x += dx;
            t.y += dy;
            AnnotationKind::Text(t)
        }
        AnnotationKind::Stroke(s) => {
            let mut s = s.clone();
            s.points = s.points.iter().map(|p| (p.0 + dx, p.1 + dy)).collect();
            AnnotationKind::Stroke(s)
        }
        AnnotationKind::Shape(s) => {
            let mut s = s.clone();
            s.x0 += dx;
            s.x1 += dx;
            s.y0 += dy;
            s.y1 += dy;
            s.corners = s.corners.iter().map(|&(x, y)| (x + dx, y + dy)).collect();
            AnnotationKind::Shape(s)
        }
        AnnotationKind::Markdown(m) => {
            let mut m = m.clone();
            m.x += dx;
            m.y += dy;
            AnnotationKind::Markdown(m)
        }
        AnnotationKind::Latex(l) => {
            let mut l = l.clone();
            l.x += dx;
            l.y += dy;
            AnnotationKind::Latex(l)
        }
        AnnotationKind::Image(img) => {
            let mut img = img.clone();
            img.x += dx;
            img.y += dy;
            AnnotationKind::Image(img)
        }
    }
}

/// Clamps a proposed translation `(dx, dy)` so a box `(bx, by, bw, bh)` stays
/// within `[0, pw] x [0, ph]`.
fn clamp_translate(bx: f64, by: f64, bw: f64, bh: f64, dx: f64, dy: f64, pw: f64, ph: f64) -> (f64, f64) {
    let min_dx = -bx;
    let max_dx = (pw - bw - bx).max(min_dx);
    let min_dy = -by;
    let max_dy = (ph - bh - by).max(min_dy);
    (dx.clamp(min_dx, max_dx), dy.clamp(min_dy, max_dy))
}

/// The translation that moves a box `(x, y, w, h)` by about `wanted`: kept on
/// a `page`-sized page and, with a `grid`, adjusted so the box's top-left
/// corner lands on a grid line.
fn snapped_move(
    grid: Option<SnapGrid>,
    (bx, by, bw, bh): (f64, f64, f64, f64),
    wanted: (f64, f64),
    page: (f64, f64),
) -> (f64, f64) {
    let (dx, dy) = clamp_translate(bx, by, bw, bh, wanted.0, wanted.1, page.0, page.1);
    match grid {
        Some(grid) => {
            let x = grid.coord(bx + dx, (page.0 - bw).max(0.0));
            let y = grid.coord(by + dy, (page.1 - bh).max(0.0));
            (x - bx, y - by)
        }
        None => (dx, dy),
    }
}

/// Combined bounding box (x, y, w, h) of several annotation kinds, e.g. for
/// clamping a Lasso group-move so the whole group stays on the page.
fn union_bounds(kinds: &[AnnotationKind]) -> (f64, f64, f64, f64) {
    union_rects(kinds.iter().map(annotation_bounds)).unwrap_or((0.0, 0.0, 0.0, 0.0))
}

/// The smallest (x, y, w, h) rectangle around all of `rects`; `None` for none.
fn union_rects(rects: impl IntoIterator<Item = (f64, f64, f64, f64)>) -> Option<(f64, f64, f64, f64)> {
    let mut iter = rects.into_iter();
    let (x0, y0, w0, h0) = iter.next()?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (x0, y0, x0 + w0, y0 + h0);
    for (x, y, w, h) in iter {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + w);
        max_y = max_y.max(y + h);
    }
    Some((min_x, min_y, max_x - min_x, max_y - min_y))
}

/// Whether (x, y, w, h) rectangle `outer` holds all of `inner`.
fn rect_contains(outer: (f64, f64, f64, f64), inner: (f64, f64, f64, f64)) -> bool {
    let (ox, oy, ow, oh) = outer;
    let (ix, iy, iw, ih) = inner;
    ix >= ox && iy >= oy && ix + iw <= ox + ow && iy + ih <= oy + oh
}

/// Whether a freeform lasso traced along `path` selects an object with the
/// given bounds: with `touching`, as soon as the two overlap anywhere (as
/// far as corners, center and path points can tell); otherwise only when
/// the whole frame lies inside the path.
fn polygon_selects(path: &[(f64, f64)], bounds: (f64, f64, f64, f64), touching: bool) -> bool {
    let (x, y, w, h) = bounds;
    let corners = frame_corners(bounds);
    if !touching {
        return corners.iter().all(|&corner| point_in_polygon(corner, path));
    }
    corners.iter().any(|&corner| point_in_polygon(corner, path))
        || point_in_polygon((x + w / 2.0, y + h / 2.0), path)
        || path.iter().any(|&(px, py)| px >= x && px <= x + w && py >= y && py <= y + h)
}

/// Whether two (x, y, w, h) rectangles overlap.
fn rects_intersect(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    let (ax, ay, aw, ah) = a;
    let (bx, by, bw, bh) = b;
    ax < bx + bw && ax + aw > bx && ay < by + bh && ay + ah > by
}

/// Even-odd (ray-casting) point-in-polygon test; `poly` need not be closed
/// (the last-to-first edge is implied). Used by the freeform Lasso to decide
/// which annotations (by their bounds center) fall inside the traced path.
fn point_in_polygon(p: (f64, f64), poly: &[(f64, f64)]) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let (px, py) = p;
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Whether `event` comes from a finger on a touchscreen.
fn is_touchscreen(event: Option<gdk::Event>) -> bool {
    event.and_then(|event| event.device()).is_some_and(|device| device.source() == gdk::InputSource::Touchscreen)
}

/// Draws a freehand stroke as a Catmull-Rom spline through the sampled points
/// (rendered as cubic Béziers), so it looks smooth instead of polygonal.
/// A single point renders as a dot. With a pressure per point the stroke's
/// width follows it (see `draw_pressure_stroke`).
/// A stroke's points (or pressures) read as one list from two - those
/// drawn so far and the ones predicted after them - without copying them
/// together.
#[derive(Clone, Copy)]
struct Joined<'a, T> {
    head: &'a [T],
    tail: &'a [T],
}

impl<'a, T> Joined<'a, T> {
    fn one(all: &'a [T]) -> Self {
        Joined { head: all, tail: &[] }
    }

    fn len(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> std::ops::Index<usize> for Joined<'_, T> {
    type Output = T;

    fn index(&self, i: usize) -> &T {
        match self.head.get(i) {
            Some(item) => item,
            None => &self.tail[i - self.head.len()],
        }
    }
}

fn draw_stroke(
    c: &cairo::Context,
    points: Joined<(f64, f64)>,
    pressures: Joined<f64>,
    color: Color,
    width: f64,
    dash: LineStyle,
    dash_start: f64,
) {
    if points.is_empty() {
        return;
    }
    let pattern = dash.pattern(width);
    if points.len() > 1 && pressures.len() == points.len() {
        if pattern.is_empty() {
            draw_pressure_stroke(c, points, pressures, color, width);
        } else {
            draw_dashed_samples(c, &pressure_samples(points, pressures, width), color, &pattern, dash_start);
        }
        return;
    }
    c.set_source_rgba(color.r, color.g, color.b, color.a);
    c.set_line_width(width.max(0.1));
    c.set_line_cap(cairo::LineCap::Round);
    c.set_line_join(cairo::LineJoin::Round);
    if points.len() == 1 {
        let (x, y) = points[0];
        c.arc(x, y, (width / 2.0).max(0.1), 0.0, std::f64::consts::TAU);
        let _ = c.fill();
        return;
    }
    c.move_to(points[0].0, points[0].1);
    for i in 0..points.len() - 1 {
        let [_, c1, c2, p2] = spline_segment(points, i);
        c.curve_to(c1.0, c1.1, c2.0, c2.1, p2.0, p2.1);
    }
    c.set_dash(&pattern, dash_start);
    let _ = c.stroke();
    c.set_dash(&[], 0.0);
}

/// A point along a line and the line's width there.
type Sample = ((f64, f64), f64);

/// Draws a broken line of varying width along `samples`, each dash filled
/// as one outline. The pattern is taken up `start` along it.
fn draw_dashed_samples(c: &cairo::Context, samples: &[Sample], color: Color, pattern: &[f64], start: f64) {
    fill_in_one_go(c, color, || {
        for dash in dashes(samples, pattern, start) {
            fill_samples(c, &dash);
        }
    });
}

/// The parts of the line along `samples` that `pattern` (on and off
/// lengths in turn), taken up `start` along it, leaves drawn. A dot is a
/// part of (nearly) no length.
fn dashes(samples: &[Sample], pattern: &[f64], start: f64) -> Vec<Vec<Sample>> {
    let mut out = Vec::new();
    // Where in the pattern it is, and how much is left of that length.
    let mut place = 0;
    let mut left = pattern[0];
    let mut skip = start.rem_euclid(pattern.iter().sum());
    while skip > left {
        skip -= left;
        place = (place + 1) % pattern.len();
        left = pattern[place];
    }
    left -= skip;
    let drawn = |place: usize| place.is_multiple_of(2);
    let mut dash = if drawn(place) { vec![samples[0]] } else { Vec::new() };
    for pair in samples.windows(2) {
        let [((ax, ay), wa), ((bx, by), wb)] = [pair[0], pair[1]];
        let len = (bx - ax).hypot(by - ay);
        let mut done = 0.0;
        while left <= len - done {
            done += left;
            let t = if len > 0.0 { done / len } else { 0.0 };
            let here = ((ax + (bx - ax) * t, ay + (by - ay) * t), wa + (wb - wa) * t);
            if drawn(place) {
                dash.push(here);
                out.push(std::mem::take(&mut dash));
            }
            place = (place + 1) % pattern.len();
            left = pattern[place];
            if drawn(place) {
                dash.push(here);
            }
        }
        left -= len - done;
        if drawn(place) {
            dash.push(pair[1]);
        }
    }
    if !dash.is_empty() {
        out.push(dash);
    }
    out
}

/// The width of a pressure stroke at `pressure`: the full width at full
/// pressure, never thinner than a fifth of it so a light touch still shows.
fn pressure_width(width: f64, pressure: f64) -> f64 {
    width * (0.2 + 0.8 * pressure.clamp(0.0, 1.0))
}

/// The Catmull-Rom segment from point `i` to the next as a cubic Bézier
/// (start, two controls, end); endpoints are duplicated so the curve
/// passes through the first and last point.
fn spline_segment(points: Joined<(f64, f64)>, i: usize) -> [(f64, f64); 4] {
    let p0 = points[i.saturating_sub(1)];
    let p1 = points[i];
    let p2 = points[i + 1];
    let p3 = points[(i + 2).min(points.len() - 1)];
    let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
    let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
    [p1, c1, c2, p2]
}

/// The point at `t` (0..1) of a cubic Bézier.
fn bezier_point([p1, c1, c2, p2]: [(f64, f64); 4], t: f64) -> (f64, f64) {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    (a * p1.0 + b * c1.0 + c * c2.0 + d * p2.0, a * p1.1 + b * c1.1 + c * c2.1 + d * p2.1)
}

/// Points along the stroke's spline (the same Catmull-Rom curve
/// `draw_stroke` draws), several per input segment, each with its width.
fn pressure_samples(points: Joined<(f64, f64)>, pressures: Joined<f64>, width: f64) -> Vec<Sample> {
    const STEPS: usize = 4;
    let mut out = vec![(points[0], pressure_width(width, pressures[0]))];
    for i in 0..points.len() - 1 {
        let curve = spline_segment(points, i);
        for step in 1..=STEPS {
            let t = step as f64 / STEPS as f64;
            let pressure = pressures[i] + (pressures[i + 1] - pressures[i]) * t;
            out.push((bezier_point(curve, t), pressure_width(width, pressure)));
        }
    }
    out
}

/// Draws a stroke whose width follows the pen pressure.
fn draw_pressure_stroke(c: &cairo::Context, points: Joined<(f64, f64)>, pressures: Joined<f64>, color: Color, width: f64) {
    fill_in_one_go(c, color, || fill_samples(c, &pressure_samples(points, pressures, width)));
}

/// Runs `fill` with `color` set; what a translucent one fills is put on
/// the page in one go, so its overlaps don't darken.
fn fill_in_one_go(c: &cairo::Context, color: Color, fill: impl FnOnce()) {
    let translucent = color.a < 1.0;
    if translucent {
        c.push_group();
        c.set_source_rgb(color.r, color.g, color.b);
    } else {
        c.set_source_rgba(color.r, color.g, color.b, color.a);
    }
    fill();
    if translucent {
        let _ = c.pop_group_to_source();
        let _ = c.paint_with_alpha(color.a);
    }
}

/// Fills a line of varying width: the outline of `samples`, offset by
/// half the local width to either side, with round ends.
fn fill_samples(c: &cairo::Context, samples: &[Sample]) {
    let normal = |i: usize| {
        let (a, _) = samples[i.saturating_sub(1)];
        let (b, _) = samples[(i + 1).min(samples.len() - 1)];
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        if len < 1e-9 { (0.0, 0.0) } else { (-dy / len, dx / len) }
    };
    c.set_fill_rule(cairo::FillRule::Winding);
    let offsets: Vec<((f64, f64), (f64, f64))> = (0..samples.len())
        .map(|i| {
            let ((x, y), w) = samples[i];
            let (nx, ny) = normal(i);
            let half = (w / 2.0).max(0.05);
            ((x + nx * half, y + ny * half), (x - nx * half, y - ny * half))
        })
        .collect();
    c.move_to(offsets[0].0.0, offsets[0].0.1);
    for (left, _) in &offsets[1..] {
        c.line_to(left.0, left.1);
    }
    for (_, right) in offsets.iter().rev() {
        c.line_to(right.0, right.1);
    }
    c.close_path();
    let _ = c.fill();
    for &((x, y), w) in [samples[0], samples[samples.len() - 1]].iter() {
        c.arc(x, y, (w / 2.0).max(0.05), 0.0, std::f64::consts::TAU);
        let _ = c.fill();
    }
}

/// Draws a rectangle, ellipse, triangle or line outline.
fn draw_shape(c: &cairo::Context, s: &ShapeAnnotation) {
    c.set_source_rgba(s.color.r, s.color.g, s.color.b, s.color.a);
    c.set_line_width(s.width.max(0.1));
    c.set_line_cap(cairo::LineCap::Round);
    c.set_line_join(cairo::LineJoin::Round);
    let (x0, y0, x1, y1) = (s.x0, s.y0, s.x1, s.y1);
    match s.shape {
        ShapeKind::Rectangle => {
            c.rectangle(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs());
        }
        ShapeKind::Ellipse => {
            let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            let (rx, ry) = ((x1 - x0).abs() / 2.0, (y1 - y0).abs() / 2.0);
            if rx > 0.0 && ry > 0.0 {
                let _ = c.save();
                c.translate(cx, cy);
                c.scale(rx, ry);
                c.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
                let _ = c.restore();
            }
        }
        ShapeKind::Line => {
            c.move_to(x0, y0);
            c.line_to(x1, y1);
        }
        ShapeKind::Arrow => {
            // The shaft takes the line style; the head stays whole.
            c.move_to(x0, y0);
            c.line_to(x1, y1);
            c.set_dash(&s.dash.pattern(s.width), 0.0);
            let _ = c.stroke();
            c.set_dash(&[], 0.0);
            let [left, right] = arrow_barbs(s);
            c.move_to(left.0, left.1);
            c.line_to(x1, y1);
            c.line_to(right.0, right.1);
        }
        ShapeKind::Polygon => {
            let corners = polygon_corners(s);
            c.move_to(corners[0].0, corners[0].1);
            for &(x, y) in &corners[1..] {
                c.line_to(x, y);
            }
            c.close_path();
        }
    }
    if s.filled() {
        // Under the outline, which is drawn over its inner half.
        let color = s.fill.color.unwrap_or(s.color);
        c.set_source_rgba(color.r, color.g, color.b, color.a * s.fill.opacity);
        let _ = c.fill_preserve();
        c.set_source_rgba(s.color.r, s.color.g, s.color.b, s.color.a);
    }
    if s.shape != ShapeKind::Arrow {
        c.set_dash(&s.dash.pattern(s.width), 0.0);
    }
    let _ = c.stroke();
    c.set_dash(&[], 0.0);
}

/// A closed shape's area, in square points.
fn shape_area(s: &ShapeAnnotation) -> f64 {
    let (w, h) = ((s.x1 - s.x0).abs(), (s.y1 - s.y0).abs());
    match s.shape {
        ShapeKind::Rectangle => w * h,
        ShapeKind::Ellipse => std::f64::consts::FRAC_PI_4 * w * h,
        ShapeKind::Line | ShapeKind::Arrow => 0.0,
        ShapeKind::Polygon => {
            let corners = polygon_corners(s);
            let twice: f64 = corners
                .iter()
                .zip(corners.iter().cycle().skip(1))
                .map(|(a, b)| a.0 * b.1 - b.0 * a.1)
                .sum();
            twice.abs() / 2.0
        }
    }
}

/// The page's annotations with the closed shape under `point` filled with
/// `fill`, or None if there is no such shape or it is filled so already.
///
/// Of shapes inside one another, the innermost one under the point is
/// filled: the smallest. So that its fill hides nothing, it then moves
/// below what overlaps it on its layer (strokes, text, the shapes inside
/// it), but stays above filled shapes around it and pictures, which would
/// otherwise hide it.
fn filled_at(
    annotations: &[Annotation],
    layers: &[Layer],
    point: (f64, f64),
    fill: ShapeFill,
) -> Option<Vec<Annotation>> {
    let mut best: Option<(usize, f64)> = None;
    for (i, a) in painted(layers, annotations) {
        let AnnotationKind::Shape(s) = &a.kind else { continue };
        if !layer_editable(layers, a.layer) || !s.shape.closed() || !inside_shape(s, point.0, point.1) {
            continue;
        }
        // Painted bottom first: of equal ones, the topmost wins.
        let area = shape_area(s);
        if best.is_none_or(|(_, smallest)| area <= smallest) {
            best = Some((i, area));
        }
    }
    let (index, area) = best?;
    let mut annotations = annotations.to_vec();
    let mut picked = annotations.remove(index);
    let AnnotationKind::Shape(s) = &mut picked.kind else { return None };
    if s.fill == fill {
        return None;
    }
    s.fill = fill;
    let bounds = annotation_bounds(&picked.kind);
    // Where it goes, as an index into the list without it.
    let mut at = index;
    let overlapping = annotations
        .iter()
        .enumerate()
        .filter(|(_, a)| a.layer == picked.layer && rects_intersect(annotation_bounds(&a.kind), bounds));
    let (mut lowest_above, mut highest_below) = (None, None);
    for (i, a) in overlapping {
        let under = match &a.kind {
            AnnotationKind::Image(_) => true,
            AnnotationKind::Shape(other) => other.filled() && shape_area(other) > area,
            _ => false,
        };
        if under {
            highest_below = Some(i);
        } else if lowest_above.is_none() {
            lowest_above = Some(i);
        }
    }
    if let Some(i) = lowest_above {
        at = at.min(i);
    }
    if let Some(i) = highest_below {
        at = at.max(i + 1);
    }
    annotations.insert(at, picked);
    Some(annotations)
}

/// Whether the page point (px, py) lies inside a closed shape's outline.
fn inside_shape(s: &ShapeAnnotation, px: f64, py: f64) -> bool {
    let (left, right) = (s.x0.min(s.x1), s.x0.max(s.x1));
    let (top, bottom) = (s.y0.min(s.y1), s.y0.max(s.y1));
    match s.shape {
        ShapeKind::Rectangle => (left..=right).contains(&px) && (top..=bottom).contains(&py),
        ShapeKind::Ellipse => {
            let (rx, ry) = ((right - left) / 2.0, (bottom - top) / 2.0);
            if rx <= 0.0 || ry <= 0.0 {
                return false;
            }
            let (dx, dy) = ((px - (left + rx)) / rx, (py - (top + ry)) / ry);
            dx * dx + dy * dy <= 1.0
        }
        ShapeKind::Line | ShapeKind::Arrow => false,
        ShapeKind::Polygon => point_in_polygon((px, py), &polygon_corners(s)),
    }
}

/// A polygon's corners. One without any (none is made so, but a file
/// could say so) is its box.
fn polygon_corners(s: &ShapeAnnotation) -> Vec<(f64, f64)> {
    if s.corners.len() >= 3 {
        s.corners.clone()
    } else {
        vec![(s.x0, s.y0), (s.x1, s.y0), (s.x1, s.y1), (s.x0, s.y1)]
    }
}

/// The ends of an arrow's two barbs, which meet at its tip (x1, y1): a
/// tenth of the arrow long, but at least a few line widths and at most a
/// third of it.
fn arrow_barbs(s: &ShapeAnnotation) -> [(f64, f64); 2] {
    let (dx, dy) = (s.x0 - s.x1, s.y0 - s.y1);
    let length = dx.hypot(dy).max(f64::EPSILON);
    let barb = (0.1 * length).max(3.0 * s.width + 6.0).min(length / 3.0);
    let (ux, uy) = (dx / length, dy / length);
    let (sin, cos) = ARROW_ANGLE.sin_cos();
    [
        (s.x1 + barb * (ux * cos - uy * sin), s.y1 + barb * (ux * sin + uy * cos)),
        (s.x1 + barb * (ux * cos + uy * sin), s.y1 + barb * (-ux * sin + uy * cos)),
    ]
}

/// Whether the eraser (a disc of `radius` at px,py) touches this annotation's
/// geometry. Text is ignored - it has its own selection/delete.
fn eraser_hits(kind: &AnnotationKind, px: f64, py: f64, radius: f64) -> bool {
    match kind {
        AnnotationKind::Text(_)
        | AnnotationKind::Markdown(_)
        | AnnotationKind::Latex(_)
        | AnnotationKind::Image(_) => false,
        AnnotationKind::Stroke(s) => {
            point_near_polyline(&s.points, false, px, py, radius + s.width / 2.0)
        }
        AnnotationKind::Shape(s) => {
            let closed = s.shape.closed();
            // A filled shape is erased from inside too, as it is seen.
            (s.filled() && inside_shape(s, px, py))
                || point_near_polyline(&shape_polyline(s), closed, px, py, radius + s.width / 2.0)
        }
    }
}

/// What the partial eraser cuts from `kind`: a stroke as it is, a shape
/// as a stroke along its outline (a broken arrow as two, its head being
/// whole); nothing for the rest (text, pictures), which the eraser leaves
/// alone anyway.
fn erasable_strokes(kind: &AnnotationKind) -> Vec<StrokeAnnotation> {
    let s = match kind {
        AnnotationKind::Stroke(s) => return vec![s.clone()],
        AnnotationKind::Shape(s) => s,
        _ => return Vec::new(),
    };
    // Straight between corners: a spline through the corners alone would
    // round them, so each side gets its own points.
    let stroke = |points: &[(f64, f64)], dash| StrokeAnnotation {
        points: subdivide(points, 2.0).into(),
        color: s.color,
        width: s.width,
        pressures: Arc::default(),
        dash,
        dash_start: 0.0,
    };
    // The outlines start where `draw_shape` starts them, for the dashes to
    // stay in place.
    let mut points = match s.shape {
        ShapeKind::Arrow if !s.dash.is_solid() => {
            let ([left, right], tip) = (arrow_barbs(s), (s.x1, s.y1));
            return vec![stroke(&[(s.x0, s.y0), tip], s.dash), stroke(&[left, tip, right], LineStyle::Solid)];
        }
        ShapeKind::Rectangle => {
            let (left, right) = (s.x0.min(s.x1), s.x0.max(s.x1));
            let (top, bottom) = (s.y0.min(s.y1), s.y0.max(s.y1));
            vec![(left, top), (right, top), (right, bottom), (left, bottom)]
        }
        ShapeKind::Ellipse => {
            // Finer than for hit-testing: it is drawn from these now.
            let (cx, cy) = ((s.x0 + s.x1) / 2.0, (s.y0 + s.y1) / 2.0);
            let (rx, ry) = ((s.x1 - s.x0).abs() / 2.0, (s.y1 - s.y0).abs() / 2.0);
            (0..96)
                .map(|i| {
                    let a = i as f64 / 96.0 * std::f64::consts::TAU;
                    (cx + rx * a.cos(), cy + ry * a.sin())
                })
                .collect()
        }
        _ => shape_polyline(s),
    };
    if s.shape.closed() {
        points.push(points[0]);
    }
    vec![stroke(&points, s.dash)]
}

/// `points` with points put in between, on the straight lines from one to
/// the next, so that none lies more than `step` from the next.
fn subdivide(points: &[(f64, f64)], step: f64) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = points.first().copied().into_iter().collect();
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let parts = ((b.0 - a.0).hypot(b.1 - a.1) / step).ceil().max(1.0) as usize;
        out.extend((1..parts).map(|k| {
            let t = k as f64 / parts as f64;
            (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
        }));
        out.push(b);
    }
    out
}

/// A point of a stroke being cut.
#[derive(Clone, Copy)]
struct CutPoint {
    at: (f64, f64),
    /// 0 for a stroke without pressures.
    pressure: f64,
    /// How far along the stroke it is.
    along: f64,
}

/// The stroke's points with more put in between, on the curve it is drawn
/// as, so that none lies much more than `step` from the next.
fn cut_points(stroke: &StrokeAnnotation, step: f64) -> Vec<CutPoint> {
    /// Straight bits each part is measured by.
    const BITS: usize = 4;
    let points = Joined::one(&stroke.points);
    let pressure = |i: usize| stroke.pressures.get(i).copied().unwrap_or(0.0);
    let mut out = Vec::new();
    let mut along = 0.0;
    for i in 0..points.len() {
        out.push(CutPoint { at: points[i], pressure: pressure(i), along });
        if i + 1 == points.len() {
            break;
        }
        let curve = spline_segment(points, i);
        let ((ax, ay), (bx, by)) = (points[i], points[i + 1]);
        let parts = ((bx - ax).hypot(by - ay) / step).ceil().max(1.0) as usize;
        let mut last = points[i];
        for bit in 1..=parts * BITS {
            let t = bit as f64 / (parts * BITS) as f64;
            let at = bezier_point(curve, t);
            along += (at.0 - last.0).hypot(at.1 - last.1);
            last = at;
            if bit % BITS == 0 && bit < parts * BITS {
                out.push(CutPoint { at, pressure: pressure(i) + (pressure(i + 1) - pressure(i)) * t, along });
            }
        }
    }
    out
}

/// What is left of `stroke` once the eraser (a disc of `radius` at
/// `center`) has gone over it: the runs of it the disc doesn't touch,
/// each a stroke of its own that goes on with the dashes where they were.
/// The stroke is first given points closely enough that the cut lands
/// where the disc's edge is.
fn erase_from_stroke(stroke: &StrokeAnnotation, center: (f64, f64), radius: f64) -> Vec<StrokeAnnotation> {
    let points = cut_points(stroke, (radius / 3.0).max(0.5));
    let reach = radius + stroke.width / 2.0;
    let mut runs: Vec<Vec<CutPoint>> = points
        .split(|p| (p.at.0 - center.0).hypot(p.at.1 - center.1) <= reach)
        .filter(|run| !run.is_empty())
        .map(<[CutPoint]>::to_vec)
        .collect();
    // A closed stroke (an outline) cut once is one piece, not two that
    // meet where the loop began. Not a dashed one: its dashes start anew
    // there, which one piece couldn't.
    let closed = points.len() > 2 && stroke.points.first() == stroke.points.last();
    let whole_ends = |runs: &[Vec<CutPoint>]| {
        runs[0][0].along == 0.0 && runs.last().and_then(|r| r.last()).map(|p| p.along) == points.last().map(|p| p.along)
    };
    if closed && stroke.dash.is_solid() && runs.len() >= 2 && whole_ends(&runs) {
        let first = runs.remove(0);
        let mut joined = runs.pop().unwrap();
        joined.extend(&first[1..]);
        runs.insert(0, joined);
    }
    let pattern = stroke.dash.pattern(stroke.width);
    let pressured = !stroke.pressures.is_empty() && stroke.pressures.len() == stroke.points.len();
    runs.into_iter()
        // A lone point left over is a speck, not worth keeping, and what
        // lies in a gap between two dashes would be there unseen.
        .filter(|run| {
            let samples: Vec<Sample> = run.iter().map(|p| (p.at, stroke.width)).collect();
            run.len() >= 2
                && (pattern.is_empty() || !dashes(&samples, &pattern, stroke.dash_start + run[0].along).is_empty())
        })
        .map(|run| StrokeAnnotation {
            points: run.iter().map(|p| p.at).collect(),
            pressures: if pressured { run.iter().map(|p| p.pressure).collect() } else { Arc::default() },
            dash_start: if stroke.dash.is_solid() { 0.0 } else { stroke.dash_start + run[0].along },
            ..stroke.clone()
        })
        .collect()
}

/// A shape's outline sampled as a polyline (for hit-testing).
fn shape_polyline(s: &ShapeAnnotation) -> Vec<(f64, f64)> {
    match s.shape {
        ShapeKind::Rectangle => vec![(s.x0, s.y0), (s.x1, s.y0), (s.x1, s.y1), (s.x0, s.y1)],
        ShapeKind::Line => vec![(s.x0, s.y0), (s.x1, s.y1)],
        ShapeKind::Polygon => polygon_corners(s),
        ShapeKind::Arrow => {
            let [left, right] = arrow_barbs(s);
            vec![(s.x0, s.y0), (s.x1, s.y1), left, (s.x1, s.y1), right]
        }
        ShapeKind::Ellipse => {
            let (cx, cy) = ((s.x0 + s.x1) / 2.0, (s.y0 + s.y1) / 2.0);
            let (rx, ry) = ((s.x1 - s.x0).abs() / 2.0, (s.y1 - s.y0).abs() / 2.0);
            (0..24)
                .map(|i| {
                    let a = i as f64 / 24.0 * std::f64::consts::TAU;
                    (cx + rx * a.cos(), cy + ry * a.sin())
                })
                .collect()
        }
    }
}

/// Whether (px,py) is within `thr` of the polyline. `closed` adds the wrap segment.
fn point_near_polyline(points: &[(f64, f64)], closed: bool, px: f64, py: f64, thr: f64) -> bool {
    match points.len() {
        0 => false,
        1 => (points[0].0 - px).hypot(points[0].1 - py) <= thr,
        _ => {
            let n = points.len();
            let last = if closed { n } else { n - 1 };
            (0..last).any(|i| {
                let a = points[i];
                let b = points[(i + 1) % n];
                dist_point_segment(px, py, a, b) <= thr
            })
        }
    }
}

/// Distance from a point to a line segment a-b.
fn dist_point_segment(px: f64, py: f64, a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len_sq = dx * dx + dy * dy;
    if len_sq <= f64::EPSILON {
        return (px - a.0).hypot(py - a.1);
    }
    let t = (((px - a.0) * dx + (py - a.1) * dy) / len_sq).clamp(0.0, 1.0);
    (px - (a.0 + t * dx)).hypot(py - (a.1 + t * dy))
}

/// Builds a cursor from a cairo-drawn ARGB surface. `hotspot` is in pixels.
fn cursor_from_draw(
    w: i32,
    h: i32,
    hotspot: (i32, i32),
    draw: impl FnOnce(&cairo::Context),
) -> Option<gdk::Cursor> {
    let (w, h) = (w.clamp(1, 256), h.clamp(1, 256));
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let c = cairo::Context::new(&surface).ok()?;
        draw(&c);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().ok()?;
    let bytes = glib::Bytes::from(&data[..]);
    let texture =
        gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, stride);
    Some(gdk::Cursor::from_texture(&texture, hotspot.0, hotspot.1, None))
}

/// Strokes the current path as a dark core with a light halo, so a cursor stays
/// visible on both light and dark backgrounds.
fn stroke_halo(c: &cairo::Context) {
    c.set_line_cap(cairo::LineCap::Round);
    c.set_source_rgba(1.0, 1.0, 1.0, 0.9);
    c.set_line_width(3.0);
    let _ = c.stroke_preserve();
    c.set_source_rgba(0.0, 0.0, 0.0, 0.95);
    c.set_line_width(1.3);
    let _ = c.stroke();
}

/// Text caret cursor: a vertical I-beam whose height tracks the on-screen font size.
fn text_cursor(height: i32) -> Option<gdk::Cursor> {
    let h = height.clamp(8, 200);
    let w = 9;
    let cx = (w / 2) as f64;
    cursor_from_draw(w, h, (w / 2, h / 2), move |c| {
        let (top, bot) = (1.5, h as f64 - 1.5);
        c.move_to(cx, top);
        c.line_to(cx, bot);
        c.move_to(cx - 3.0, top);
        c.line_to(cx + 3.0, top);
        c.move_to(cx - 3.0, bot);
        c.line_to(cx + 3.0, bot);
        stroke_halo(c);
    })
}

/// Whether `event` comes from a stylus's eraser end: a tool of the eraser
/// type, or a stylus with a barrel button held (the Surface Pen's reports
/// as button 2, others' as button 3). `INKPDF_DEBUG_PEN` prints what the
/// stylus reports, to see how a pen sends its eraser.
fn is_eraser_end(event: Option<gdk::Event>, state: gdk::ModifierType) -> bool {
    let Some(tool) = event.and_then(|event| event.device_tool()) else {
        return false;
    };
    if std::env::var_os("INKPDF_DEBUG_PEN").is_some() {
        eprintln!("inkpdf pen: tool {:?}, serial {}, state {:?}", tool.tool_type(), tool.serial(), state);
    }
    tool.tool_type() == gdk::DeviceToolType::Eraser
        || state.intersects(gdk::ModifierType::BUTTON2_MASK | gdk::ModifierType::BUTTON3_MASK)
}

/// Eraser cursor: a ring whose diameter tracks the on-screen eraser size.
fn circle_cursor(diameter: i32) -> Option<gdk::Cursor> {
    let d = diameter.clamp(6, 200);
    let size = d + 4;
    let center = size as f64 / 2.0;
    cursor_from_draw(size, size, (size / 2, size / 2), move |c| {
        c.arc(center, center, d as f64 / 2.0, 0.0, std::f64::consts::TAU);
        stroke_halo(c);
    })
}

/// Pen/shape cursor: a small, fixed-size "+".
/// Draws the laser pointer: its trail, fading with age, and its dot.
fn draw_laser(c: &cairo::Context, laser: &Laser) {
    const RED: (f64, f64, f64) = (1.0, 0.13, 0.1);
    let now = std::time::Instant::now();
    let life = |at: std::time::Instant| 1.0 - ((now - at).as_secs_f64() / LASER_FADE.as_secs_f64()).min(1.0);
    c.set_line_cap(cairo::LineCap::Round);
    c.set_line_join(cairo::LineJoin::Round);
    // A wide faint glow under a narrow bright core.
    for (width, strength) in [(14.0, 0.25), (5.0, 0.95)] {
        c.set_line_width(width);
        for pair in laser.trail.windows(2) {
            let [Some((from, _)), Some((to, at))] = pair else {
                continue;
            };
            c.set_source_rgba(RED.0, RED.1, RED.2, strength * life(*at));
            c.move_to(from.0, from.1);
            c.line_to(to.0, to.1);
            let _ = c.stroke();
        }
    }
    if let Some((x, y)) = laser.at {
        c.set_source_rgba(RED.0, RED.1, RED.2, 0.3);
        c.arc(x, y, 11.0, 0.0, std::f64::consts::TAU);
        let _ = c.fill();
        c.set_source_rgb(RED.0, RED.1, RED.2);
        c.arc(x, y, 5.0, 0.0, std::f64::consts::TAU);
        let _ = c.fill();
    }
}

fn plus_cursor() -> Option<gdk::Cursor> {
    let size = 17;
    let m = size as f64 / 2.0;
    cursor_from_draw(size, size, (size / 2, size / 2), move |c| {
        c.move_to(2.0, m);
        c.line_to(size as f64 - 2.0, m);
        c.move_to(m, 2.0);
        c.line_to(m, size as f64 - 2.0);
        stroke_halo(c);
    })
}

fn draw_overlay(c: &cairo::Context, page: &Page, index: usize, zoom: f64, overlay: &Overlay) {
    // Outline every box the active Text/Markdown/Latex tool could edit, so
    // the user can see where a click will land.
    if let Some(kind) = overlay.place_kind {
        for annotation in page.annotations.iter().filter(|a| layer_editable(overlay.layers, a.layer)) {
            let matches = matches!(
                (&annotation.kind, kind),
                (AnnotationKind::Text(_), TextEditKind::Text)
                    | (AnnotationKind::Markdown(_), TextEditKind::Markdown)
                    | (AnnotationKind::Latex(_), TextEditKind::Latex)
            );
            if matches {
                let (x, y, w, h) = annotation_bounds(&annotation.kind);
                stroke_box(c, x, y, w, h, zoom, BOX_ANNOTATION);
            }
        }
    }

    if let Some((sel_page, id)) = overlay.selected
        && sel_page == index
        && let Some(annotation) = page.annotations.iter().find(|a| a.id == id)
    {
        let (x, y, w, h) = annotation_bounds(&annotation.kind);
        stroke_selection_handles(c, x, y, w, h, zoom);
    }

    if let Some(ed) = overlay.editing
        && ed.page == index
    {
        let l = ed.laid_out(c);

        // Highlight the selected characters.
        if let Some((s, e)) = ed.selection() {
            let (r, g, b, a) = SELECTION_FILL;
            c.set_source_rgba(r, g, b, a);
            for i in s..e {
                if ed.glyphs[i].ch == '\n' {
                    continue;
                }
                let (x0, line) = l.positions[i];
                let (x1, _) = l.positions[i + 1];
                let top = line as f64 * l.line_height;
                c.rectangle(ed.x + x0, ed.y + top, x1 - x0, l.line_height);
            }
            let _ = c.fill();
        }

        draw_laid_out_glyphs(c, ed.x, ed.y, ed.size, &ed.glyphs, &l);

        let (bw, bh) = (l.max_width.max(MIN_BOX_WIDTH), l.line_height * l.line_count as f64);
        stroke_box(c, ed.x, ed.y, bw, bh, zoom, BOX_ACTIVE);
        draw_caret(c, ed, &l, zoom);
    }

    if let Some(ds) = overlay.dragging
        && ds.page == index
    {
        draw_annotation(c, &ds.annotation.kind);
        let (x, y, w, h) = annotation_bounds(&ds.annotation.kind);
        stroke_box(c, x, y, w, h, zoom, BOX_ACTIVE);
    }

    // The Lasso selection: one frame with resize handles around the lot,
    // plus a faint box per object when there are several.
    if let Some((sel_page, ids)) = overlay.lasso_selected
        && *sel_page == index
    {
        let boxes: Vec<(f64, f64, f64, f64)> = page
            .annotations
            .iter()
            .filter(|a| ids.contains(&a.id))
            .map(|a| annotation_bounds(&a.kind))
            .collect();
        stroke_selection_group(c, &boxes, zoom);
    }

    // The in-progress Lasso gesture: a rect/freeform marquee, or the group being dragged.
    if let Some(op) = overlay.lasso_op {
        match op {
            LassoOp::Rect { page: op_page, start, current } if *op_page == index => {
                let (x0, y0) = *start;
                let (x1, y1) = *current;
                stroke_box(c, x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs(), zoom, BOX_ACTIVE);
            }
            LassoOp::Freeform { page: op_page, points } if *op_page == index && points.len() >= 2 => {
                let (r, g, b, _) = BOX_ACTIVE;
                c.set_source_rgba(r, g, b, 1.0);
                c.set_line_width(1.5 / zoom);
                c.move_to(points[0].0, points[0].1);
                for &(x, y) in &points[1..] {
                    c.line_to(x, y);
                }
                c.close_path();
                let _ = c.stroke();
            }
            LassoOp::Move { page: op_page, lifted, .. } | LassoOp::Scale { page: op_page, lifted, .. }
                if *op_page == index =>
            {
                for annotation in lifted {
                    draw_annotation(c, &annotation.kind);
                }
                let boxes: Vec<(f64, f64, f64, f64)> = lifted.iter().map(|a| annotation_bounds(&a.kind)).collect();
                stroke_selection_group(c, &boxes, zoom);
            }
            _ => {}
        }
    }

    // Live preview of the in-progress pen stroke or shape.
    if let Some(draw) = overlay.drawing {
        match draw {
            Draw::Stroke { page, hold: Hold { shape: Some(shape), .. }, .. } if *page == index => {
                draw_shape(c, shape);
            }
            Draw::Stroke { page, points, pressures, pressured, color, width, model, dash, .. } if *page == index => {
                // The predicted points (a few) after the ones drawn so far.
                let tail: Vec<(f64, f64)> = model.prediction.iter().map(|(point, _)| *point).collect();
                let tail_pressures: Vec<f64> =
                    if *pressured { model.prediction.iter().map(|(_, p)| *p).collect() } else { Vec::new() };
                let pressures: &[f64] = if *pressured { pressures } else { &[] };
                draw_stroke(
                    c,
                    Joined { head: points, tail: &tail },
                    Joined { head: pressures, tail: &tail_pressures },
                    *color,
                    *width,
                    *dash,
                    0.0,
                );
            }
            Draw::Shape { page, shape, start, end, color, width, fill, dash, .. } if *page == index => {
                draw_shape(
                    c,
                    &ShapeAnnotation {
                        shape: *shape,
                        x0: start.0,
                        y0: start.1,
                        x1: end.0,
                        y1: end.1,
                        color: *color,
                        width: *width,
                        fill: *fill,
                        corners: Vec::new(),
                        dash: *dash,
                    },
                );
            }
            _ => {}
        }
    }
}

/// Strokes a bounding box (context in page-point space).
fn stroke_box(c: &cairo::Context, x: f64, y: f64, w: f64, h: f64, zoom: f64, rgba: (f64, f64, f64, f64)) {
    let (r, g, b, a) = rgba;
    c.set_source_rgba(r, g, b, a);
    c.set_line_width(1.0 / zoom);
    c.rectangle(x, y, w, h);
    let _ = c.stroke();
}

/// Selection outline with small corner handles (for move/select mode).
fn stroke_selection_handles(c: &cairo::Context, x: f64, y: f64, w: f64, h: f64, zoom: f64) {
    let (r, g, b, _) = BOX_ACTIVE;
    c.set_source_rgba(r, g, b, 1.0);
    c.set_line_width(1.5 / zoom);
    c.rectangle(x, y, w, h);
    let _ = c.stroke();

    let half = 3.0 / zoom;
    for (hx, hy) in [(x, y), (x + w, y), (x, y + h), (x + w, y + h)] {
        c.rectangle(hx - half, hy - half, 2.0 * half, 2.0 * half);
    }
    let _ = c.fill();
}

/// The frame of a multi-object selection: a faint box per object when there
/// are several, and around all of them one frame with a resize handle on
/// each corner.
fn stroke_selection_group(c: &cairo::Context, boxes: &[(f64, f64, f64, f64)], zoom: f64) {
    let Some(frame) = union_rects(boxes.iter().copied()) else {
        return;
    };
    let (r, g, b, _) = BOX_ACTIVE;
    if boxes.len() > 1 {
        for &(x, y, w, h) in boxes {
            stroke_box(c, x, y, w, h, zoom, (r, g, b, 0.45));
        }
    }
    let (x, y, w, h) = frame;
    c.set_source_rgba(r, g, b, 1.0);
    c.set_line_width(1.5 / zoom);
    c.rectangle(x, y, w, h);
    let _ = c.stroke();

    let half = HANDLE_HALF / zoom;
    for (hx, hy) in frame_corners(frame) {
        c.rectangle(hx - half, hy - half, 2.0 * half, 2.0 * half);
        c.set_source_rgb(1.0, 1.0, 1.0);
        let _ = c.fill_preserve();
        c.set_source_rgba(r, g, b, 1.0);
        let _ = c.stroke();
    }
}

fn draw_caret(c: &cairo::Context, ed: &TextEdit, l: &TextLayout, zoom: f64) {
    let (x, line) = l.positions.get(ed.cursor).copied().unwrap_or((0.0, 0));
    let cx = ed.x + x;
    let top = ed.y + line as f64 * l.line_height;
    let (r, g, b, a) = BOX_ACTIVE;
    c.set_source_rgba(r, g, b, a);
    c.set_line_width(1.0 / zoom);
    c.move_to(cx, top);
    c.line_to(cx, top + l.line_height);
    let _ = c.stroke();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page_text(lines: &[(&str, f32)]) -> PageText {
        // Monospaced 10 pt characters, each line 12 pt tall at height y.
        let mut chars = Vec::new();
        for (text, y) in lines {
            for (i, ch) in text.chars().enumerate() {
                let x = 10.0 + i as f32 * 10.0;
                chars.push((ch, [x, *y, x + 10.0, y + 12.0]));
            }
            chars.push(('\n', [0.0; 4]));
        }
        PageText { chars }
    }

    fn find_in_page_text(text: &PageText, query: &str) -> Vec<Vec<Rect>> {
        hits_in(&SearchText::new(text), text, &fold_query(query))
    }

    #[test]
    fn search_ignores_case_and_line_breaks() {
        let text = page_text(&[("The Fourier", 100.0), ("transform of f", 120.0)]);
        assert_eq!(find_in_page_text(&text, "fourier").len(), 1);
        // A hit over a line break covers both lines with a box each.
        let hits = find_in_page_text(&text, "fourier  TRANSFORM");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].len(), 2);
        assert_eq!(hits[0][0], (50.0, 100.0, 70.0, 12.0));
        assert_eq!(hits[0][1].1, 120.0);
        assert!(find_in_page_text(&text, "laplace").is_empty());
        assert!(find_in_page_text(&text, "   ").is_empty());
    }

    #[test]
    fn characters_are_found_under_and_near_the_pointer() {
        let text = page_text(&[("abc", 100.0), ("def", 120.0)]);
        // Inside 'b' (x 20..30, y 100..112).
        assert_eq!(char_at(&text, 25.0, 105.0, true), Some(1));
        // Off to the right of the first line: nothing exact, but the
        // nearest is the line's last character rather than the line below.
        assert_eq!(char_at(&text, 80.0, 106.0, true), None);
        assert_eq!(char_at(&text, 80.0, 106.0, false), Some(2));
        // The line break between the lines is never picked.
        assert_eq!(char_at(&text, 0.0, 0.0, false), Some(0));
    }

    #[test]
    fn a_highlight_is_a_straight_stroke_as_tall_as_the_line() {
        let stroke = highlight_stroke((10.0, 100.0, 60.0, 12.0), MARKER_COLOR);
        assert_eq!(stroke.width, 12.0);
        assert_eq!(*stroke.points, [(13.0, 106.0), (67.0, 106.0)]);
    }

    #[test]
    fn marks_on_turned_text_run_up_or_down() {
        // Three letters below each other: read downwards, they stand on
        // their boxes' left side; read upwards, on the right one.
        let mut chars: Vec<(char, CharBox)> =
            (0..3).map(|i| ('a', [100.0, 10.0 * i as f32, 112.0, 10.0 * i as f32 + 10.0])).collect();
        let under = |chars: &[(char, CharBox)]| {
            let lines = text_lines(chars);
            assert_eq!(lines.len(), 1);
            let highlight = highlight_stroke(lines[0].rect(), MARKER_COLOR);
            assert_eq!((highlight.width, highlight.points[0].0, highlight.points[1].0), (12.0, 106.0, 106.0));
            let points = underline_stroke(&lines[0], Color::BLACK).points;
            assert_eq!(points[0].0, points[1].0);
            points[0].0
        };
        assert!((100.0..102.0).contains(&under(&chars)));
        chars.reverse();
        assert!((110.0..112.0).contains(&under(&chars)));
        // A space next to a narrow letter doesn't end the line.
        let narrow = [('A', 0.0, 10.0), (' ', 10.0, 14.0), ('i', 14.0, 17.0), ('l', 17.0, 20.0), (' ', 20.0, 24.0), ('i', 24.0, 27.0)];
        let narrow = narrow.map(|(ch, y1, y2)| (ch, [100.0, y1, 112.0, y2]));
        assert_eq!(text_lines(&narrow).len(), 1);
        // Upright text is underlined at the bottom of its box.
        let line = page_text(&[("abc", 100.0)]);
        let points = underline_stroke(&text_lines(&line.chars)[0], Color::BLACK).points;
        assert!(points[0].1 == points[1].1 && (110.0..112.0).contains(&points[0].1));
    }

    #[test]
    fn turning_a_page_four_times_brings_strokes_back() {
        let stroke = AnnotationKind::Stroke(StrokeAnnotation {
            points: Arc::from([(10.0, 20.0), (100.0, 300.0)]),
            color: Color::BLACK,
            width: 2.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        });
        // A4: each turn swaps the page's width and height.
        let (mut kind, mut w, mut h) = (stroke.clone(), 595.0, 842.0);
        kind = rotate_annotation(&kind, true, w, h);
        (w, h) = (h, w);
        // A quarter turn clockwise: the top left corner goes to the top right.
        let AnnotationKind::Stroke(s) = &kind else { panic!() };
        assert_eq!(s.points[0], (842.0 - 20.0, 10.0));
        for _ in 0..3 {
            kind = rotate_annotation(&kind, true, w, h);
            (w, h) = (h, w);
        }
        assert_eq!(kind, stroke);
        // Counterclockwise undoes clockwise.
        let there = rotate_annotation(&stroke, true, 595.0, 842.0);
        assert_eq!(rotate_annotation(&there, false, 842.0, 595.0), stroke);
    }

    #[test]
    fn turned_pictures_stay_upright_and_move_with_the_page() {
        let image = AnnotationKind::Image(ImageAnnotation {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 50.0,
            bytes: std::sync::Arc::from(Vec::new()),
            crop: None,
        });
        let AnnotationKind::Image(turned) = rotate_annotation(&image, true, 595.0, 842.0) else { panic!() };
        // Same size; its middle (50, 25) lands at (842 - 25, 50).
        assert_eq!((turned.width, turned.height), (100.0, 50.0));
        assert_eq!((turned.x + 50.0, turned.y + 25.0), (817.0, 50.0));
    }

    #[test]
    fn turned_points_match_the_turned_drawing() {
        // turn_context and turn_point agree for every turn.
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).unwrap();
        let c = cairo::Context::new(&surface).unwrap();
        let (w, h) = (200.0, 100.0);
        for turns in 0..4 {
            let (tw, th) = if turns % 2 == 1 { (h, w) } else { (w, h) };
            c.identity_matrix();
            turn_context(&c, turns, tw, th);
            let (x, y) = c.user_to_device(30.0, 10.0);
            let (ex, ey) = turn_point(turns, (w, h), (30.0, 10.0));
            assert!((x - ex).abs() < 1e-9 && (y - ey).abs() < 1e-9, "turns {turns}");
        }
    }

    #[test]
    fn text_running_down_a_turned_page_makes_one_box_per_line() {
        // Three characters stacked downwards, then a second such line.
        let column = |x: f32| (0..3).map(move |i| ('a', [x, 10.0 * i as f32, x + 12.0, 10.0 * i as f32 + 10.0]));
        let chars: Vec<_> = column(100.0).chain(column(80.0)).collect();
        assert_eq!(line_boxes(&chars), vec![(100.0, 0.0, 12.0, 30.0), (80.0, 0.0, 12.0, 30.0)]);
    }

    fn picture(crop: Option<(f64, f64, f64, f64)>) -> ImageAnnotation {
        ImageAnnotation { x: 100.0, y: 50.0, width: 40.0, height: 30.0, bytes: Vec::new().into(), crop }
    }

    #[test]
    fn a_crop_keeps_the_picture_where_it_was_on_the_page() {
        // Uncropped: the box is the whole picture.
        assert_eq!(uncropped_box(&picture(None)), (100.0, 50.0, 40.0, 30.0));
        // The right half of a picture: the whole one reaches out to the left.
        let half = picture(Some((0.5, 0.0, 0.5, 1.0)));
        assert_eq!(uncropped_box(&half), (60.0, 50.0, 80.0, 30.0));
        // Keeping the top left quarter of the whole picture.
        let full = (60.0, 50.0, 80.0, 30.0);
        let quarter = cropped_picture(&half, full, (60.0, 50.0, 40.0, 15.0));
        assert_eq!((quarter.x, quarter.y, quarter.width, quarter.height), (60.0, 50.0, 40.0, 15.0));
        assert_eq!(quarter.crop, Some((0.0, 0.0, 0.5, 0.5)));
        // Widening the crop to everything drops it.
        assert_eq!(cropped_picture(&half, full, full).crop, None);
    }

    #[test]
    fn a_cropped_picture_draws_only_the_part_kept() {
        // A 20 x 10 picture: red on the left half, blue on the right.
        let png = {
            let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 20, 10).unwrap();
            let c = cairo::Context::new(&surface).unwrap();
            c.set_source_rgb(1.0, 0.0, 0.0);
            c.rectangle(0.0, 0.0, 10.0, 10.0);
            c.fill().unwrap();
            c.set_source_rgb(0.0, 0.0, 1.0);
            c.rectangle(10.0, 0.0, 10.0, 10.0);
            c.fill().unwrap();
            drop(c);
            let mut png = Vec::new();
            surface.write_to_png(&mut png).unwrap();
            png
        };
        // Its right half, drawn into a 40 x 40 box.
        let img = ImageAnnotation { x: 0.0, y: 0.0, width: 40.0, height: 40.0, bytes: png.into(), crop: Some((0.5, 0.0, 0.5, 1.0)) };
        let mut target = cairo::ImageSurface::create(cairo::Format::ARgb32, 40, 40).unwrap();
        {
            let c = cairo::Context::new(&target).unwrap();
            draw_image(&c, &img);
        }
        target.flush();
        let stride = target.stride() as usize;
        let data = target.data().unwrap();
        // ARGB32 in memory: blue, green, red, alpha.
        for x in [2, 20, 37] {
            let px = &data[20 * stride + x * 4..20 * stride + x * 4 + 4];
            assert!(px[0] > 200 && px[2] < 50, "pixel {x} should be blue, got {px:?}");
        }
    }

    #[test]
    fn crop_handles_stay_inside_the_picture_and_keep_a_minimum_size() {
        let full = (0.0, 0.0, 100.0, 80.0);
        // Dragging the top left corner past the picture stops at its edge.
        assert_eq!(dragged_crop(0, full, full, -30.0, -30.0), full);
        // Dragging the right edge past the left one leaves CROP_MIN.
        assert_eq!(dragged_crop(3, full, full, -200.0, 0.0), (0.0, 0.0, CROP_MIN, 80.0));
        // The bottom edge moves on its own.
        assert_eq!(dragged_crop(5, full, full, 0.0, -20.0), (0.0, 0.0, 100.0, 60.0));
        // Moving the kept box keeps it inside the picture.
        let keep = (10.0, 10.0, 50.0, 40.0);
        assert_eq!(dragged_crop(CROP_MOVE, keep, full, 100.0, -100.0), (50.0, 0.0, 50.0, 40.0));
    }

    #[test]
    fn a_page_grows_for_a_stroke_and_shrinks_back_only_to_its_content() {
        let mut page = a4_page();
        // Reaching 100 pt past the right edge and 50 below the bottom.
        let grown = grown_margins(&page, (A4.0 + 100.0, A4.1 + 50.0)).unwrap();
        assert_eq!((grown.right, grown.bottom), (100.0, 50.0));
        set_margins(&mut page, grown);
        assert_eq!((page.width, page.height), (A4.0 + 100.0, A4.1 + 50.0));
        assert_eq!(page.background_rect(), (0.0, 0.0, A4.0, A4.1));
        // Already big enough: no change.
        assert_eq!(grown_margins(&page, (10.0, 10.0)), None);
        // With a stroke out to 60 pt past the old edge, it can shrink to
        // there but no further; with nothing out there, all the way.
        assert_eq!(least_margins(&page).right, 0.0);
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Stroke(StrokeAnnotation {
                points: Arc::from([(A4.0 - 10.0, 100.0), (A4.0 + 60.0, 100.0)]),
                color: Color::BLACK,
                width: 2.0,
                pressures: Arc::default(),
                dash: LineStyle::Solid,
                dash_start: 0.0,
            }),
        });
        // (and the line's ink, a point beyond its middle).
        let least = least_margins(&page);
        assert_eq!((least.right, least.bottom), (61.0, 0.0));
    }

    #[test]
    fn a_pdf_page_with_margins_exports_with_its_pdf_inside_them() {
        // A 100 x 100 pt PDF page, black all over, with 50 pt of room to the
        // right and below.
        let path = std::env::temp_dir().join(format!("inkpdf-margin-test-{}.pdf", Uuid::new_v4()));
        {
            let surface = cairo::PdfSurface::new(100.0, 100.0, &path).unwrap();
            let c = cairo::Context::new(&surface).unwrap();
            c.paint().unwrap();
            c.show_page().unwrap();
            surface.finish();
        }
        let source: std::sync::Arc<[u8]> = std::fs::read(&path).unwrap().into();
        let mut doc = Document::new();
        doc.add_source(PdfSource { name: "margin.pdf".into(), bytes: source });
        let mut page = Page {
            id: Uuid::new_v4(),
            kind: PageKind::Pdf { page_index: 0, source: 0, turns: 0 },
            width: 100.0,
            height: 100.0,
            annotations: Vec::new(),
            margins: Margins::default(),
        };
        set_margins(&mut page, Margins { left: 0.0, top: 0.0, right: 50.0, bottom: 50.0 });
        doc.pages.push(page.into());
        render_document_to_pdf_local(&doc, &path).expect("export should succeed");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();

        let pdf = PdfDocument::from_bytes(bytes.into()).unwrap();
        assert_eq!(pdf.page_size(0), (150.0, 150.0));
        let mut surface = pdf.render_page_argb(0, 0, 150, 150, 1.0).unwrap();
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let dark = |x: usize, y: usize| data[y * stride + x * 4] < 0x80;
        assert!(dark(50, 50), "the PDF page keeps its place");
        assert!(!dark(125, 50) && !dark(50, 125), "the room around it is blank");
    }

    #[test]
    fn page_texts_are_kept_up_to_a_number_of_characters() {
        let text = |n: usize| Rc::new(PageText { chars: vec![('x', [0.0; 4]); n] });
        let key = |i: usize| (0, i, 0, 0, 0);
        let mut cache = TextCache::default();
        let third = TEXT_CACHE_CHARS / 3;
        cache.insert(key(0), text(third), None);
        cache.insert(key(1), text(third), None);
        cache.insert(key(2), text(third), None);
        // Page 0 used again: page 1 is now the one used longest ago.
        assert!(cache.get(&key(0)).is_some());
        cache.insert(key(3), text(third), None);
        assert!(cache.peek(&key(1)).is_none());
        assert!(cache.peek(&key(0)).is_some() && cache.peek(&key(3)).is_some());
        assert!(cache.chars <= TEXT_CACHE_CHARS);
        // The one to keep stays, even as the oldest.
        cache.insert(key(4), text(third), Some(key(2)));
        assert!(cache.peek(&key(2)).is_some());
        assert!(cache.peek(&key(0)).is_none());
        // One page bigger than all of it is still kept, alone.
        cache.insert(key(5), text(TEXT_CACHE_CHARS * 2), Some(key(2)));
        assert!(cache.peek(&key(5)).is_some());
        assert_eq!(cache.texts.len(), 2);
    }

    #[test]
    fn search_hits_map_back_past_wider_characters() {
        // 'Ä' and 'ß' take two bytes folded; the hit must still point at
        // the right characters (and their boxes).
        let text = page_text(&[("Äpfel  und Süßes", 100.0)]);
        let searched = SearchText::new(&text);
        assert_eq!(searched.find(&fold_query("SÜSSES")).count(), 0);
        let hits: Vec<_> = searched.find(&fold_query("süßes")).collect();
        assert_eq!(hits, vec![(11, 15)]);
        assert_eq!(text.chars[11].0, 'S');
        assert_eq!(searched.find(&fold_query("äpfel und")).collect::<Vec<_>>(), vec![(0, 9)]);
        assert_eq!(searched.find("").count(), 0);
    }

    #[test]
    fn two_lists_read_as_one() {
        let joined = Joined { head: &[1, 2][..], tail: &[3][..] };
        assert_eq!((joined.len(), joined[0], joined[1], joined[2]), (3, 1, 2, 3));
        assert!(Joined::<u8>::one(&[]).is_empty());
        // Drawn the same whether the prediction is apart or copied on.
        let points = [(0.0, 0.0), (10.0, 5.0), (20.0, 0.0), (30.0, 5.0)];
        let pressures = [0.2, 0.4, 0.6, 0.8];
        let apart = pressure_samples(
            Joined { head: &points[..2], tail: &points[2..] },
            Joined { head: &pressures[..3], tail: &pressures[3..] },
            8.0,
        );
        assert_eq!(apart, pressure_samples(Joined::one(&points), Joined::one(&pressures), 8.0));
    }

    #[test]
    fn presenting_fits_every_page_and_gives_each_a_view_of_its_own() {
        let page = |width: f64, height: f64| {
            let mut page = a4_page();
            page.width = width;
            page.height = height;
            page
        };
        // A portrait page and a smaller one on a wide view: fitted by height.
        let pages = [page(600.0, 800.0), page(300.0, 400.0)];
        let z = presenting_zoom(&pages, (1280.0, 800.0));
        assert!((z - 1.0).abs() < 1e-9);
        let tops = presenting_tops(&pages, z, 800.0);
        assert_eq!(tops, vec![0.0, 800.0 + 200.0, 1600.0]);
        // Each page's band holds the middle of its view.
        assert_eq!(page_slot(&tops, 400.0), Some(0));
        assert_eq!(page_slot(&tops, 1200.0), Some(1));
        // A wide slide on the same view: fitted by width, centered up and down.
        let slides = [page(1600.0, 900.0)];
        let z = presenting_zoom(&slides, (1280.0, 800.0));
        assert!((z - 0.8).abs() < 1e-9);
        assert_eq!(presenting_tops(&slides, z, 800.0), vec![40.0, 800.0]);
    }

    #[test]
    fn the_laser_shows_its_dot_and_a_trail_only_while_it_is_fresh() {
        let now = std::time::Instant::now();
        let old = now - LASER_FADE * 2;
        let laser = Laser {
            at: Some((10.0, 10.0)),
            pressed: None,
            trail: vec![
                Some(((20.0, 30.0), now)),
                Some(((80.0, 30.0), now)),
                None,
                Some(((20.0, 60.0), old)),
                Some(((80.0, 60.0), old)),
            ],
            fading: false,
        };
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 100, 100).unwrap();
        let stride = surface.stride() as usize;
        {
            let c = cairo::Context::new(&surface).unwrap();
            c.set_source_rgb(1.0, 1.0, 1.0);
            let _ = c.paint();
            draw_laser(&c, &laser);
        }
        surface.flush();
        let data = surface.data().unwrap();
        // Rgb24 is stored B, G, R, x: red where the green channel is low.
        let red = |x: usize, y: usize| data[y * stride + x * 4 + 1] < 100;
        assert!(red(10, 10), "the dot");
        assert!(red(50, 30), "a fresh trail");
        assert!(!red(50, 60), "a faded one is gone");
        assert!(!red(50, 45), "nothing joins two strokes of it");
    }

    #[test]
    fn a_height_falls_in_the_slot_of_the_page_above_it() {
        let tops = [16.0, 116.0, 316.0, 416.0];
        assert_eq!(page_slot(&tops, -5.0), Some(0));
        assert_eq!(page_slot(&tops, 115.9), Some(0));
        assert_eq!(page_slot(&tops, 116.0), Some(1));
        assert_eq!(page_slot(&tops, 350.0), Some(2));
        assert_eq!(page_slot(&tops, 1e9), Some(2));
        assert_eq!(page_slot(&[16.0], 50.0), None);
        assert_eq!(page_slot(&[], 50.0), None);
    }

    #[test]
    fn search_finds_every_occurrence() {
        let text = page_text(&[("abab ab", 10.0)]);
        assert_eq!(find_in_page_text(&text, "ab").len(), 3);
    }

    #[test]
    fn pressure_widths_stay_between_a_fifth_and_the_full_width() {
        assert_eq!(pressure_width(10.0, 1.0), 10.0);
        assert_eq!(pressure_width(10.0, 0.0), 2.0);
        assert_eq!(pressure_width(10.0, 7.0), 10.0);
        let samples = pressure_samples(Joined::one(&[(0.0, 0.0), (10.0, 0.0), (20.0, 0.0)]), Joined::one(&[0.0, 0.5, 1.0]), 10.0);
        // The first point, then four per segment, ending on the last point.
        assert_eq!(samples.len(), 9);
        assert_eq!(samples[8].0, (20.0, 0.0));
        assert!(samples.windows(2).all(|w| w[1].1 >= w[0].1), "width follows the rising pressure");
    }

    #[test]
    fn strokes_saved_before_pressure_existed_still_load() {
        let json = r#"{"points":[[0.0,0.0],[5.0,5.0]],"color":{"r":0.0,"g":0.0,"b":0.0,"a":1.0},"width":2.0}"#;
        let stroke: StrokeAnnotation = serde_json::from_str(json).unwrap();
        assert!(stroke.pressures.is_empty());
        // An even stroke is written without the field.
        assert!(!serde_json::to_string(&stroke).unwrap().contains("pressures"));
    }

    /// Zig-zag input along a horizontal line must come out flatter than it went in.
    #[test]
    fn pen_model_smooths_jittery_input() {
        let mut model = PenModel::new((0.0, 0.0));
        let mut points = model.feed(ModelerInputEventType::Down, (0.0, 0.0), 0.0, 1.0);
        for i in 1..=20 {
            let jitter = if i % 2 == 0 { 0.8 } else { -0.8 };
            points.extend(model.feed(
                ModelerInputEventType::Move,
                (i as f64 * 2.0, jitter),
                i as f64 * 0.01,
                1.0,
            ));
        }
        points.extend(model.feed(ModelerInputEventType::Up, (42.0, 0.0), 0.21, 1.0));
        assert!(points.len() > 21, "modeler should upsample the input");
        let max_dev = points.iter().map(|(p, _)| p.1.abs()).fold(0.0, f64::max);
        assert!(max_dev < 0.5, "deviation {max_dev} should stay well below the 0.8 input jitter");
    }

    /// Holding the pen still for a while mid-stroke must not freeze it: raw
    /// gaps above ~0.11 s would make the modeler reject every further event
    /// (TooFarApart), so `cap_time` compresses the pause away.
    #[test]
    fn pen_model_survives_a_pause_while_drawing() {
        let mut model = PenModel::new((0.0, 0.0));
        model.feed(ModelerInputEventType::Down, (0.0, 0.0), 0.0, 1.0);
        for i in 1..=5 {
            let raw = i as f64 * 0.01;
            let time = model.cap_time(raw);
            model.feed(ModelerInputEventType::Move, (i as f64 * 2.0, 0.0), time, 1.0);
        }

        // 2 s pause with the button held, then the stroke continues.
        let time = model.cap_time(2.05);
        assert!(
            time - model.last_time <= MAX_INPUT_GAP + 1e-9,
            "the pause must be compressed, got a fed gap of {}",
            time - model.last_time
        );
        let points = model.feed(ModelerInputEventType::Move, (12.0, 0.0), time, 1.0);
        assert!(!points.is_empty(), "stroke must keep producing points after a pause");

        // Later events stay on the compressed timeline (no re-frozen stroke).
        let time = model.cap_time(2.06);
        let points = model.feed(ModelerInputEventType::Move, (14.0, 0.0), time, 1.0);
        assert!(!points.is_empty(), "stroke must still work on the event after the pause");
    }

    fn a4_page() -> SharedPage {
        Page {
            id: Uuid::new_v4(),
            kind: PageKind::Blank {
                color: Color::WHITE,
                pattern: PagePattern::Plain,
                pattern_spacing: DEFAULT_PATTERN_SPACING,
            },
            width: A4.0,
            height: A4.1,
            margins: Margins::default(),
            annotations: vec![],
        }
        .into()
    }

    fn text_page(x: f64, y: f64, content: &str) -> SharedPage {
        let mut page = a4_page();
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Text(TextAnnotation {
                x,
                y,
                size: TEXT_SIZE,
                runs: vec![TextRun { text: content.into(), style: TextStyle::default() }],
            }),
        });
        page
    }

    fn glyphs_of(s: &str) -> Vec<Glyph> {
        let style = Rc::new(TextStyle::default());
        s.chars().map(|ch| Glyph { ch, style: style.clone() }).collect()
    }

    fn empty_edit() -> TextEdit {
        TextEdit {
            page: 0,
            x: 0.0,
            y: 0.0,
            size: TEXT_SIZE,
            glyphs: Vec::new(),
            cursor: 0,
            anchor: None,
            id: Uuid::new_v4(),
            index: None,
            layer: Uuid::nil(),
            kind: TextEditKind::Text,
            wrap: f64::INFINITY,
        }
    }

    #[test]
    fn what_was_lifted_goes_back_to_its_place() {
        let mut page = text_page(10.0, 10.0, "0");
        for i in 1..5 {
            page.annotations.push(text_page(10.0, 10.0, &i.to_string()).annotations.remove(0));
        }
        let before = page.annotations.clone();
        let lifted = vec![(1, before[1].clone()), (3, before[3].clone()), (4, before[4].clone())];
        page.annotations.retain(|a| lifted.iter().all(|(_, l)| l.id != a.id));
        put_back(&mut page.annotations, lifted);
        assert_eq!(page.annotations, before);

        // What a step to undo took away doesn't stay selected.
        let pages = [SharedPage::from(page)];
        let mut selected = Some((0, vec![before[2].id, Uuid::new_v4()]));
        keep_selected(&mut selected, &pages);
        assert_eq!(selected, Some((0, vec![before[2].id])));
        selected = Some((0, vec![Uuid::new_v4()]));
        keep_selected(&mut selected, &pages);
        assert_eq!(selected, None);
    }

    #[test]
    fn a_box_typed_past_the_pages_bottom_moves_up() {
        let mut page = text_page(10.0, 10.0, "first");
        let typed = |y: f64, text: &str, index| {
            let glyphs = glyphs_of(text);
            TextEdit { y, glyphs, index, ..empty_edit() }
        };
        let bottom = page.height;
        typed(bottom - 5.0, "one\ntwo\nthree", None).put_on(&mut page);
        let (_, y, _, h) = annotation_bounds(&page.annotations[1].kind);
        assert!((y + h - bottom).abs() < 0.01, "{y} + {h} ends at {bottom}");
        // One that was there keeps its place among the others and on the page.
        typed(50.0, "under", Some(0)).put_on(&mut page);
        assert_eq!(annotation_bounds(&page.annotations[0].kind).1, 50.0);
        // Nothing typed, nothing kept.
        typed(50.0, "", None).put_on(&mut page);
        assert_eq!(page.annotations.len(), 3);
    }

    #[test]
    fn markdown_headings_are_bold_and_quotes_keep_their_lines() {
        let lines = parse_markdown_lines("### Before Thursday\n\n> Ask: why\n> no uniform convergence?\n>\n> > nested\n\nafter");
        let bold = |l: &MdLine| l.pieces.iter().all(|p| matches!(p, MdPiece::Run(r) if r.bold));
        assert!(bold(&lines[0]), "{:?}", lines[0]);
        assert_eq!(lines[0].size_scale, heading_scale(HeadingLevel::H3));
        let quotes: Vec<usize> = lines.iter().map(|l| l.quote).collect();
        assert_eq!(quotes, vec![0, 1, 1, 2, 0], "{lines:?}");
        assert!(!bold(&lines[1]));
        // Quoted lines take room for their bar.
        let (plain_w, _) = measure_markdown(TEXT_SIZE, "no uniform");
        let (quoted_w, _) = measure_markdown(TEXT_SIZE, "> no uniform");
        assert!(quoted_w > plain_w);
    }

    #[test]
    fn typed_sources_wrap_at_the_page_edge_and_plain_text_does_not() {
        let source = "\\frac{1}{\\pi} \\int_{-\\pi}^{\\pi} x^2 dx = \\sum_{n=1}^{\\infty} \\frac{4}{n^2}";
        let mut ed = empty_edit();
        ed.glyphs = glyphs_of(source);
        let (wide, one_line) = ed.extent();

        ed.kind = TextEditKind::Latex;
        ed.wrap = TextEdit::wrap_for(TextEditKind::Latex, 400.0, Some(595.0));
        let (w, h) = ed.extent();
        assert!(w <= ed.wrap + 0.5, "{w} wider than {}", ed.wrap);
        assert!(h > one_line, "the source should take more than one line");
        assert!(wide > ed.wrap);

        // Every glyph keeps its caret position, the lines in order.
        let lines: Vec<usize> = with_scratch(|c| ed.laid_out(c).positions.iter().map(|p| p.1).collect(), vec![]);
        assert_eq!(lines.len(), ed.glyphs.len() + 1);
        assert!(lines.windows(2).all(|w| w[0] <= w[1]));

        // Lines break at spaces where they can: each wrapped line starts a word.
        let positions = with_scratch(|c| ed.laid_out(c).positions, vec![]);
        for i in 1..ed.glyphs.len() {
            if positions[i].1 != positions[i - 1].1 {
                assert_eq!(ed.glyphs[i - 1].ch, ' ', "line broken mid-word at {i}");
            }
        }

        // Plain text and boxes far from the edge don't wrap.
        assert_eq!(TextEdit::wrap_for(TextEditKind::Text, 400.0, Some(595.0)), f64::INFINITY);
        assert_eq!(TextEdit::wrap_for(TextEditKind::Latex, 590.0, Some(595.0)), MIN_WRAP);
    }

    #[test]
    fn a_word_longer_than_the_line_breaks_where_it_must() {
        let mut ed = empty_edit();
        ed.glyphs = glyphs_of(&"x".repeat(200));
        ed.wrap = 50.0;
        let (w, h) = ed.extent();
        assert!(w <= 50.5);
        assert!(h > 3.0 * text_line_height(TEXT_SIZE));
        // A click on the second line puts the caret there.
        let second = ed.cursor_at(0.0, text_line_height(TEXT_SIZE) * 1.5);
        assert!(second > 0 && second < 200);
    }

    fn text_of(ed: &TextEdit) -> String {
        ed.glyphs.iter().map(|g| g.ch).collect()
    }

    #[test]
    fn undo_snapshots_share_stroke_points_and_step_both_ways() {
        let mut page = a4_page();
        let stroke = StrokeAnnotation {
            points: (0..1000).map(|i| (i as f64, 0.0)).collect(),
            color: Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
            width: 2.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        };
        page.annotations.push(Annotation { id: Uuid::new_v4(), layer: Uuid::nil(), kind: AnnotationKind::Stroke(stroke) });
        let snapshot = vec![page.clone()];
        let points = |pages: &[SharedPage]| match &pages[0].annotations[0].kind {
            AnnotationKind::Stroke(s) => s.points.clone(),
            _ => unreachable!(),
        };
        assert!(Arc::ptr_eq(&points(&snapshot), &points(std::slice::from_ref(&page))));

        let mut history = History::default();
        assert!(!history.can_step(false));
        history.record(snapshot);
        assert!(history.can_step(false) && !history.can_step(true));
        let back = history.step(vec![], false).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(history.peek_opposite(false).map(Vec::len), Some(0));
        assert!(history.can_step(true));
    }

    #[test]
    fn what_one_drag_of_a_slider_changes_is_one_step_to_undo() {
        let mut history = History::default();
        history.record(vec![]);
        for _ in 0..2 {
            history.slide = Slide::Pressed;
            (0..5).for_each(|_| history.record_slide(vec![]));
        }
        assert_eq!(history.undo.len(), 3);
        // Another change ends the slide, as does undoing it.
        history.record(vec![]);
        history.record_slide(vec![]);
        assert_eq!(history.undo.len(), 5);
        history.slide = Slide::Pressed;
        history.record_slide(vec![]);
        history.step(vec![], false);
        history.record_slide(vec![]);
        assert_eq!(history.undo.len(), 6);
    }

    /// A PNG `w` x `h` pixels, all one color.
    fn png(w: i32, h: i32, (r, g, b): (f64, f64, f64)) -> std::sync::Arc<[u8]> {
        let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, w, h).unwrap();
        {
            let c = cairo::Context::new(&surface).unwrap();
            c.set_source_rgb(r, g, b);
            c.paint().unwrap();
        }
        let mut bytes = Vec::new();
        surface.write_to_png(&mut bytes).unwrap();
        bytes.into()
    }

    #[test]
    fn pictures_decode_about_as_big_as_they_are_drawn() {
        let photo = png(1600, 1200, (1.0, 0.0, 0.0));
        assert_eq!(picture_size(&photo), Some((1600, 1200)));
        let mut cache = PictureCache::default();
        // Drawn at a fifth of its size: decoded at a quarter.
        let (small, shrink) = cache.get(&photo, 0.2).unwrap();
        assert_eq!((shrink, small.width(), small.height()), (4, 400, 300));
        // Smaller still: the quarter-size decode serves.
        assert_eq!(cache.get(&photo, 0.1).unwrap().1, 4);
        // Bigger: decoded again, at full size.
        let (full, shrink) = cache.get(&photo, 0.9).unwrap();
        assert_eq!((shrink, full.width()), (1, 1600));
        assert_eq!(cache.get(&photo, 0.2).unwrap().1, 1);
        // Garbage is remembered as undecodable.
        let junk: std::sync::Arc<[u8]> = std::sync::Arc::from(&b"not a picture"[..]);
        assert!(cache.get(&junk, 1.0).is_none());
        assert_eq!(picture_size(&junk), None);
    }

    #[test]
    fn a_gone_picture_never_shows_for_another() {
        let mut cache = PictureCache::default();
        let red = png(8, 8, (1.0, 0.0, 0.0));
        cache.get(&red, 1.0).unwrap();
        let red_key = red.as_ptr() as usize;
        drop(red);
        // Held weakly, the gone picture's memory isn't reused meanwhile...
        let blue = png(8, 8, (0.0, 0.0, 1.0));
        assert_ne!(blue.as_ptr() as usize, red_key);
        let (surface, _) = cache.get(&blue, 1.0).unwrap();
        let mut copy = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).unwrap();
        {
            let c = cairo::Context::new(&copy).unwrap();
            c.set_source_surface(&surface, 0.0, 0.0).unwrap();
            c.paint().unwrap();
        }
        let data = copy.data().unwrap();
        assert_eq!((data[0], data[2]), (255, 0), "blue (BGRA)");
        // ...and once trimmed, it is let go.
        assert!(!cache.pictures.contains_key(&red_key));
    }

    #[test]
    fn a_page_is_put_together_again_from_its_kept_background() {
        let mut page = a4_page();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut cache = PageCache::default();
        // An empty page is its background.
        let bare = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        let background = cache.background(0, &BackgroundKey::of(&page, pw, ph)).unwrap();
        assert_eq!(bare.to_raw_none(), background.to_raw_none());
        // Drawing onto it would spoil the background: refused.
        let line = AnnotationKind::Stroke(StrokeAnnotation {
            points: Arc::from([(10.0, 10.0), (200.0, 10.0)]),
            color: Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
            width: 4.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        });
        assert!(!cache.draw_onto(0, (pw, ph), 1.0, &line));
        // The page changes: put together from the same background.
        page.annotations.push(Annotation { id: Uuid::new_v4(), layer: Uuid::nil(), kind: line.clone() });
        cache.remove(&0);
        let drawn = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        assert_ne!(drawn.to_raw_none(), background.to_raw_none());
        let kept = cache.background(0, &BackgroundKey::of(&page, pw, ph)).unwrap();
        assert_eq!(kept.to_raw_none(), background.to_raw_none());
        // Now a render of its own: a new stroke goes straight onto it.
        assert!(cache.draw_onto(0, (pw, ph), 1.0, &line));
        assert!(!cache.draw_onto(0, (pw + 1, ph), 1.0, &line), "not onto one of another size");
        // A background for other paper doesn't count.
        let mut ruled = page.clone();
        ruled.kind = PageKind::Blank { color: Color::WHITE, pattern: PagePattern::Grid, pattern_spacing: 20.0 };
        assert!(cache.background(0, &BackgroundKey::of(&ruled, pw, ph)).is_none());
    }

    #[test]
    fn a_spot_on_a_page_is_found_again_at_another_zoom() {
        let pages = vec![a4_page(), a4_page(), a4_page()];
        // A point a third down page 2, at 100% in an area 900 wide.
        let (tops1, tops2) = (page_tops(&pages, 1.0), page_tops(&pages, 2.0));
        let (x0, y0) = page_origin(&pages, &tops1, 1.0, 900.0, 1).unwrap();
        assert_eq!(y0, PAGE_GAP + A4.1 + PAGE_GAP);
        let spot = page_spot(&pages, &tops1, 1.0, 900.0, (x0 + 100.0, y0 + 280.0)).unwrap();
        assert_eq!(spot, (1, 100.0, 280.0));
        // At 200% (gaps stay 16 px) the same spot lies there.
        let (x2, y2) = page_origin(&pages, &tops2, 2.0, 1300.0, 1).unwrap();
        assert_eq!((x2, y2), ((1300.0 - 2.0 * A4.0) / 2.0, PAGE_GAP + 2.0 * A4.1 + PAGE_GAP));
        // In a gap, the page above it; past the end, the last page.
        assert_eq!(page_spot(&pages, &tops1, 1.0, 900.0, (450.0, y0 - 4.0)).unwrap().0, 0);
        assert_eq!(page_spot(&pages, &tops1, 1.0, 900.0, (450.0, y0 + 1.0)).unwrap().0, 1);
        assert_eq!(page_spot(&pages, &tops1, 1.0, 900.0, (450.0, -50.0)).unwrap().0, 0);
        assert_eq!(page_spot(&pages, &tops1, 1.0, 900.0, (450.0, 1e6)).unwrap().0, 2);
        assert_eq!(page_spot(&[], &page_tops(&[], 1.0), 1.0, 900.0, (0.0, 0.0)), None);
    }

    #[test]
    fn a_zoom_gesture_scales_around_the_fingers_and_follows_them() {
        // A wide, long document scrolled into its middle: free to follow.
        let live = LiveZoom {
            base: 1.0,
            scale: 2.0,
            anchor: (1300.0, 5300.0),
            start: (100.0, 200.0),
            now: (130.0, 190.0),
            view: (1000.0, 800.0),
            scroll: (1200.0, 5100.0),
            content: (3000.0, 20000.0),
            area_w: 3000.0,
        };
        // The anchor moves with the fingers; the rest spreads out from it.
        assert_eq!(live.shows((1300.0, 5300.0)), (1330.0, 5290.0));
        assert_eq!(live.shows((1310.0, 5300.0)), (1350.0, 5290.0));
        for p in [(0.0, 0.0), (1310.0, 5320.0), (-40.0, 900.0)] {
            let back = live.under(live.shows(p));
            assert!((back.0 - p.0).abs() < 1e-9 && (back.1 - p.1).abs() < 1e-9);
        }
        // A page narrower than the view stays centered, as laid out after.
        let narrow = LiveZoom {
            base: 1.0,
            scale: 1.5,
            anchor: (900.0, 400.0),
            start: (900.0, 400.0),
            now: (900.0, 400.0),
            view: (1280.0, 750.0),
            scroll: (0.0, 0.0),
            content: (644.0, 8000.0),
            area_w: 1280.0,
        };
        assert_eq!(narrow.shows((640.0, 0.0)).0, 640.0);
        // At the document's top, zooming out keeps the top at the view's top.
        let out = LiveZoom { scale: 0.5, ..narrow };
        assert_eq!(out.shows((640.0, 0.0)), (640.0, 0.0));
    }

    #[test]
    fn renders_from_before_a_zoom_stay_until_the_page_changes() {
        let surface = || cairo::ImageSurface::create(cairo::Format::ARgb32, 4, 4).unwrap();
        let mut cache = PageCache::default();
        cache.insert(0, surface());
        cache.insert(1, surface());
        cache.zoomed(1.5);
        assert!(cache.get(&0).is_none());
        assert_eq!(cache.stale(&0).map(|(_, at)| *at), Some(1.5));
        // Rendering a page anew replaces its stale render...
        cache.insert(0, surface());
        assert!(cache.get(&0).is_some() && cache.stale(&0).is_none());
        // ...and a page that changed shows no stale render of itself.
        cache.remove(&1);
        assert!(cache.stale(&1).is_none());
    }

    #[test]
    fn hit_test_maps_click_to_page_local_point() {
        let pages = vec![a4_page(), a4_page()];
        let width = A4.0 + 2.0 * PAGE_GAP;
        let left = PAGE_GAP;

        let hit = hit_test(&pages, &page_tops(&pages, 1.0), 1.0, width, left + 10.0, PAGE_GAP + 20.0);
        assert_eq!(hit, Some((0, 10.0, 20.0)));

        let second_top = PAGE_GAP + A4.1 + PAGE_GAP;
        let hit2 = hit_test(&pages, &page_tops(&pages, 1.0), 1.0, width, left + 5.0, second_top + 1.0);
        assert_eq!(hit2, Some((1, 5.0, 1.0)));

        assert_eq!(hit_test(&pages, &page_tops(&pages, 1.0), 1.0, width, 2.0, 2.0), None);
    }

    #[test]
    fn arranging_moves_the_chosen_to_one_end_and_keeps_every_order() {
        let notes: Vec<Annotation> = (0..5).map(|i| text_page(i as f64 * 10.0, 0.0, "x").annotations.remove(0)).collect();
        let id = |i: usize| notes[i].id;
        let order = |list: &[Annotation]| list.iter().map(|a| notes.iter().position(|n| n.id == a.id).unwrap()).collect::<Vec<_>>();

        let mut front = notes.clone();
        arrange(&mut front, &[id(3), id(1)], true);
        assert_eq!(order(&front), [0, 2, 4, 1, 3]);

        let mut back = notes.clone();
        arrange(&mut back, &[id(3), id(1)], false);
        assert_eq!(order(&back), [1, 3, 0, 2, 4]);

        let mut nothing = notes.clone();
        arrange(&mut nothing, &[], true);
        assert_eq!(order(&nothing), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn annotation_at_hits_inside_and_misses_outside() {
        let page = text_page(100.0, 200.0, "Hello");
        assert_eq!(annotation_at(&page, &[], 101.0, 201.0), Some(0));
        assert_eq!(annotation_at(&page, &[], 10.0, 10.0), None);
    }

    #[test]
    fn text_is_found_under_a_shape_and_a_shape_is_no_text() {
        let mut page = text_page(100.0, 200.0, "Hello");
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Shape(ShapeAnnotation {
                shape: ShapeKind::Rectangle,
                x0: 50.0,
                y0: 50.0,
                x1: 400.0,
                y1: 400.0,
                color: Color::BLACK,
                width: 1.0,
                fill: ShapeFill::NONE,
                corners: Vec::new(),
                dash: LineStyle::Solid,
            }),
        });
        assert_eq!(annotation_at(&page, &[], 101.0, 201.0), Some(1));
        assert_eq!(topmost_at(&page, &[], 101.0, 201.0, holds_text), Some(0));
        assert_eq!(topmost_at(&page, &[], 300.0, 300.0, holds_text), None);
    }

    #[test]
    fn annotation_at_also_hits_strokes_and_shapes() {
        // Strokes/shapes must be clickable too, not just text (select/move/lasso
        // all rely on this hit-test).
        let mut page = a4_page();
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Stroke(StrokeAnnotation {
                points: Arc::from([(10.0, 10.0), (50.0, 10.0)]),
                color: Color::BLACK,
                width: 2.0,
                pressures: Arc::default(),
                dash: LineStyle::Solid,
                dash_start: 0.0,
            }),
        });
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Shape(ShapeAnnotation {
                shape: ShapeKind::Rectangle,
                x0: 100.0,
                y0: 100.0,
                x1: 150.0,
                y1: 150.0,
                color: Color::BLACK,
                width: 1.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        }),
        });
        assert_eq!(annotation_at(&page, &[], 30.0, 10.0), Some(0), "inside the stroke's bounds");
        assert_eq!(annotation_at(&page, &[], 120.0, 120.0), Some(1), "inside the shape");
        assert_eq!(annotation_at(&page, &[], 300.0, 300.0), None, "empty area");
    }

    #[test]
    fn hidden_and_locked_layers_are_not_hit_and_upper_layers_win() {
        let (below, above) = (Uuid::nil(), Uuid::new_v4());
        let mut layers = vec![Layer::first(), Layer { id: above, name: "Top".into(), visible: true, locked: false }];
        let mark = |layer| Annotation {
            id: Uuid::new_v4(),
            layer,
            kind: AnnotationKind::Shape(ShapeAnnotation {
                shape: ShapeKind::Rectangle,
                x0: 100.0,
                y0: 100.0,
                x1: 150.0,
                y1: 150.0,
                color: Color::BLACK,
                width: 1.0,
                fill: ShapeFill::NONE,
                corners: Vec::new(),
                dash: LineStyle::Solid,
            }),
        };
        let mut page = a4_page();
        // The upper layer's mark comes first in the list, the lower's last.
        page.annotations.push(mark(above));
        page.annotations.push(mark(below));
        assert_eq!(annotation_at(&page, &layers, 120.0, 120.0), Some(0), "the upper layer is on top");
        layers[1].locked = true;
        assert_eq!(annotation_at(&page, &layers, 120.0, 120.0), Some(1), "a locked layer is passed over");
        layers[0].visible = false;
        assert_eq!(annotation_at(&page, &layers, 120.0, 120.0), None, "a hidden layer can't be hit");
        let drawn: Vec<usize> = painted(&layers, &page.annotations).into_iter().map(|(i, _)| i).collect();
        assert_eq!(drawn, vec![0], "only shown layers are drawn");
    }

    #[test]
    fn text_edit_insert_delete_and_navigate() {
        let mut ed = empty_edit();
        for ch in "abc".chars() {
            ed.insert(ch, TextStyle::default());
        }
        assert_eq!((text_of(&ed), ed.cursor), ("abc".to_string(), 3));

        ed.move_left(false);
        ed.insert('X', TextStyle::default());
        assert_eq!((text_of(&ed), ed.cursor), ("abXc".to_string(), 3));

        ed.backspace();
        assert_eq!((text_of(&ed), ed.cursor), ("abc".to_string(), 2));

        ed.move_home(false);
        assert_eq!(ed.cursor, 0);
        ed.move_end(false);
        assert_eq!(ed.cursor, 3);
        ed.delete_forward(); // at end -> no-op
        assert_eq!(text_of(&ed), "abc");
    }

    #[test]
    fn text_edit_vertical_keeps_column() {
        let mut ed = empty_edit();
        ed.glyphs = glyphs_of("ab\ncd");
        ed.cursor = 5; // end of "cd"
        ed.move_up(false);
        assert_eq!(ed.cursor, 2);
        ed.move_down(false);
        assert_eq!(ed.cursor, 5);
    }

    #[test]
    fn shift_selects_and_color_applies_to_selection_only() {
        let mut ed = empty_edit();
        ed.glyphs = glyphs_of("abcd");
        ed.cursor = 1;
        ed.move_right(true); // select "b"
        ed.move_right(true); // select "bc"
        assert_eq!(ed.selection(), Some((1, 3)));

        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        assert!(ed.style_selection(|s| s.color = red));
        assert_eq!(ed.glyphs[0].style.color, Color::BLACK);
        assert_eq!(ed.glyphs[1].style.color, red);
        assert_eq!(ed.glyphs[2].style.color, red);
        assert_eq!(ed.glyphs[3].style.color, Color::BLACK);

        // Runs merge same-style neighbors.
        let runs = ed.to_runs();
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[1].text, "bc");
    }

    #[test]
    fn ctrl_word_navigation_jumps_by_word() {
        let mut ed = empty_edit();
        ed.glyphs = glyphs_of("foo bar baz");
        ed.cursor = ed.glyphs.len();
        ed.move_word_left(false);
        assert_eq!(ed.cursor, 8); // start of "baz"
        ed.move_word_left(false);
        assert_eq!(ed.cursor, 4); // start of "bar"
        ed.move_word_right(false);
        assert_eq!(ed.cursor, 7); // end of "bar"
    }

    #[test]
    fn marker_and_bold_apply_to_selection() {
        let mut ed = empty_edit();
        ed.glyphs = glyphs_of("abcd");
        ed.anchor = Some(1);
        ed.cursor = 3; // "bc" selected

        let yellow = Color { r: 1.0, g: 0.9, b: 0.2, a: 0.4 };
        assert!(ed.style_selection(|s| s.highlight = Some(yellow)));
        assert!(ed.style_selection(|s| s.bold = true));
        assert_eq!(ed.glyphs[0].style.highlight, None);
        assert_eq!(ed.glyphs[1].style.highlight, Some(yellow));
        assert!(ed.glyphs[2].style.bold);
        assert!(!ed.glyphs[3].style.bold);
    }

    #[test]
    fn typing_replaces_selection() {
        let mut ed = empty_edit();
        ed.glyphs = glyphs_of("abcd");
        ed.anchor = Some(1);
        ed.cursor = 3; // "bc" selected
        ed.insert('X', TextStyle::default());
        assert_eq!(text_of(&ed), "aXd");
        assert_eq!(ed.cursor, 2);
    }

    #[test]
    fn text_annotation_renders_pixels() {
        let page = text_page(50.0, 50.0, "Hello");
        let mut cache = PageCache::default();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        drop(cache);
        surface.flush();

        let data = surface.data().unwrap();
        let non_white = data.iter().filter(|&&b| b != 0xFF).count();
        assert!(non_white > 0, "text should render as dark pixels on the white page");
    }

    /// Annotations baked into a zoomed page raster must scale with the page -
    /// on PDF pages too, not just blank ones: a shape at (100, 100)..(140, 140)
    /// pt at zoom 2 belongs at pixels (200, 200)..(280, 280).
    #[test]
    fn pdf_page_annotations_scale_with_zoom() {
        let page = Page {
            id: Uuid::new_v4(),
            kind: PageKind::Pdf { page_index: 0, source: 0, turns: 0 },
            width: 200.0,
            height: 200.0,
            margins: Margins::default(),
            annotations: vec![Annotation {
                id: Uuid::new_v4(),
                layer: Uuid::nil(),
                kind: AnnotationKind::Shape(ShapeAnnotation {
                    shape: ShapeKind::Line,
                    x0: 100.0,
                    y0: 120.0,
                    x1: 140.0,
                    y1: 120.0,
                    color: Color::BLACK,
                    width: 6.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        }),
            }],
        };
        let mut cache = PageCache::default();
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 2.0, 400, 400).unwrap();
        drop(cache);
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let dark = |x: usize, y: usize| data[y * stride + x * 4] < 0x80;
        assert!(dark(240, 240), "line should be drawn at the zoomed position");
        assert!(!dark(120, 120), "line must not be drawn at the unzoomed position");
    }

    /// A tiny valid PNG (solid dark square), generated via cairo so the test
    /// needs no fixture file.
    #[test]
    fn snap_grid_rounds_to_the_nearest_line_and_stays_on_the_page() {
        let grid = SnapGrid { enabled: true, size: 10.0, offset: 0.0 };
        assert_eq!(grid.coord(14.9, 100.0), 10.0);
        assert_eq!(grid.coord(15.1, 100.0), 20.0);
        // The line past the page edge is out of reach: one line back.
        assert_eq!(grid.coord(97.0, 95.0), 90.0);
        assert_eq!(grid.point((3.0, 26.0), (100.0, 100.0)), (0.0, 30.0));

        // The offset shifts every line.
        let shifted = SnapGrid { enabled: true, size: 10.0, offset: 4.0 };
        assert_eq!(shifted.coord(11.0, 100.0), 14.0);
        assert_eq!(shifted.coord(1.0, 100.0), 4.0);
    }

    #[test]
    fn snapped_move_puts_the_top_left_corner_on_the_grid() {
        let grid = SnapGrid { enabled: true, size: 10.0, offset: 0.0 };
        let page = (200.0, 200.0);
        let bounds = (13.0, 27.0, 40.0, 5.0);
        // Free: exactly as dragged.
        assert_eq!(snapped_move(None, bounds, (6.0, 2.0), page), (6.0, 2.0));
        // Snapped: 19 -> 20, 29 -> 30.
        assert_eq!(snapped_move(Some(grid), bounds, (6.0, 2.0), page), (7.0, 3.0));
        // Near the right edge the last grid line that still fits wins:
        // x may go up to 160, and 160 is on the grid.
        assert_eq!(snapped_move(Some(grid), bounds, (500.0, 0.0), page).0, 147.0);
    }

    #[test]
    fn rect_contains_needs_the_whole_inner_rect() {
        let outer = (0.0, 0.0, 10.0, 10.0);
        assert!(rect_contains(outer, (2.0, 2.0, 3.0, 3.0)));
        assert!(rect_contains(outer, outer));
        assert!(!rect_contains(outer, (8.0, 2.0, 3.0, 3.0)), "sticks out on the right");
    }

    #[test]
    fn polygon_selects_touching_versus_enclosed() {
        let square = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let inside = (2.0, 2.0, 3.0, 3.0);
        let straddling = (8.0, 2.0, 6.0, 3.0);
        let outside = (20.0, 20.0, 3.0, 3.0);
        assert!(polygon_selects(&square, inside, false));
        assert!(polygon_selects(&square, inside, true));
        assert!(!polygon_selects(&square, straddling, false));
        assert!(polygon_selects(&square, straddling, true));
        assert!(!polygon_selects(&square, outside, true));
        // An object bigger than the lasso drawn inside it is still touched.
        assert!(polygon_selects(&square, (-5.0, -5.0, 30.0, 30.0), true));
    }

    #[test]
    fn scale_factors_follow_the_dragged_corner() {
        let page = (1000.0, 1000.0);
        // Frame (100,100)-(200,150), dragging the bottom-right corner.
        let (handle, anchor) = ((200.0, 150.0), (100.0, 100.0));
        assert_eq!(scale_factors(handle, anchor, (300.0, 125.0), false, page), (2.0, 0.5));
        // Uniform: one factor, the larger of the two.
        assert_eq!(scale_factors(handle, anchor, (300.0, 125.0), true, page), (2.0, 2.0));
        // Dragging past the anchor doesn't flip the frame.
        assert_eq!(scale_factors(handle, anchor, (0.0, 0.0), false, page), (MIN_SCALE, MIN_SCALE));
        // The top-left handle works against the bottom-right anchor.
        assert_eq!(scale_factors(anchor, handle, (0.0, 100.0), false, page), (2.0, 1.0));
        // A frame with no height (a straight line) only scales along its length.
        assert_eq!(scale_factors((200.0, 100.0), (100.0, 100.0), (250.0, 140.0), false, page), (1.5, 1.0));
        assert_eq!(scale_factors((200.0, 100.0), (100.0, 100.0), (250.0, 140.0), true, page), (1.5, 1.5));
    }

    #[test]
    fn scale_factors_keep_the_frame_on_the_page() {
        // Room for 3x to the right, 2x downwards.
        let (handle, anchor) = ((200.0, 150.0), (100.0, 100.0));
        let page = (400.0, 200.0);
        assert_eq!(scale_factors(handle, anchor, (900.0, 900.0), false, page), (3.0, 2.0));
        assert_eq!(scale_factors(handle, anchor, (900.0, 900.0), true, page), (2.0, 2.0));
    }

    #[test]
    fn scale_annotation_scales_geometry_about_the_anchor() {
        let stroke = AnnotationKind::Stroke(StrokeAnnotation {
            points: Arc::from([(10.0, 10.0), (20.0, 30.0)]),
            color: Color::BLACK,
            width: 3.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        });
        let AnnotationKind::Stroke(scaled) = scale_annotation(&stroke, (10.0, 10.0), 2.0, 0.5) else {
            panic!("kind changed");
        };
        assert_eq!(*scaled.points, [(10.0, 10.0), (30.0, 20.0)]);
        assert_eq!(scaled.width, 3.0, "line width is not part of the geometry");

        let text = AnnotationKind::Text(TextAnnotation { x: 20.0, y: 20.0, size: 12.0, runs: vec![] });
        let AnnotationKind::Text(scaled) = scale_annotation(&text, (10.0, 10.0), 2.0, 2.0) else {
            panic!("kind changed");
        };
        assert_eq!((scaled.x, scaled.y, scaled.size), (30.0, 30.0, 24.0));

        let image = AnnotationKind::Image(ImageAnnotation {
            x: 10.0,
            y: 10.0,
            width: 40.0,
            height: 20.0,
            bytes: tiny_png().into(),
            crop: None,
        });
        let AnnotationKind::Image(scaled) = scale_annotation(&image, (10.0, 10.0), 1.5, 1.5) else {
            panic!("kind changed");
        };
        assert_eq!((scaled.width, scaled.height), (60.0, 30.0));
    }

    #[test]
    fn equal_sides_turn_a_drag_into_a_square_that_fits_the_page() {
        let rule = ShapeRule { equal_sides: true, ..Default::default() };
        let page = (100.0, 100.0);
        assert_eq!(constrain_shape_end(ShapeKind::Ellipse, (10.0, 10.0), (10.0, 10.0), (50.0, 30.0), rule, page), (50.0, 50.0));
        // Dragging up and to the left works the same way.
        assert_eq!(constrain_shape_end(ShapeKind::Rectangle, (60.0, 60.0), (60.0, 60.0), (50.0, 30.0), rule, page), (30.0, 30.0));
        // Only 20 points of room below the start: the side stops there.
        assert_eq!(constrain_shape_end(ShapeKind::Ellipse, (10.0, 80.0), (10.0, 80.0), (70.0, 95.0), rule, page), (30.0, 100.0));
        // Without the rule the pointer is taken as is.
        assert_eq!(
            constrain_shape_end(ShapeKind::Ellipse, (10.0, 10.0), (10.0, 10.0), (50.0, 30.0), ShapeRule::default(), page),
            (50.0, 30.0)
        );
    }

    #[test]
    fn axis_lock_straightens_a_line_without_changing_its_length() {
        let rule = ShapeRule { axis_lock: Some(5.0), ..Default::default() };
        let page = (500.0, 500.0);
        // Nearly horizontal: same end x (the length), start's y.
        assert_eq!(constrain_shape_end(ShapeKind::Line, (10.0, 20.0), (10.0, 20.0), (137.0, 23.0), rule, page), (137.0, 20.0));
        // Nearly vertical.
        assert_eq!(constrain_shape_end(ShapeKind::Line, (10.0, 20.0), (10.0, 20.0), (8.0, 300.0), rule, page), (10.0, 300.0));
        // A real diagonal is left alone, and so are a short slanted line
        // and a rectangle.
        assert_eq!(constrain_shape_end(ShapeKind::Line, (10.0, 20.0), (10.0, 20.0), (137.0, 90.0), rule, page), (137.0, 90.0));
        assert_eq!(constrain_shape_end(ShapeKind::Line, (10.0, 20.0), (10.0, 20.0), (22.0, 24.0), rule, page), (22.0, 24.0));
        assert_eq!(constrain_shape_end(ShapeKind::Rectangle, (10.0, 20.0), (10.0, 20.0), (137.0, 23.0), rule, page), (137.0, 23.0));

        // The start snapped 4 points up onto the grid; the hand still drew
        // a level line, so it is level - on the grid line.
        assert_eq!(constrain_shape_end(ShapeKind::Line, (10.0, 24.0), (10.0, 20.0), (260.0, 26.0), rule, page), (260.0, 20.0));
    }

    #[test]
    fn angle_steps_turn_a_line_in_45_degree_steps() {
        let rule = ShapeRule { angle_steps: true, ..Default::default() };
        let (x, y) = constrain_shape_end(ShapeKind::Line, (100.0, 100.0), (100.0, 100.0), (160.0, 150.0), rule, (500.0, 500.0));
        assert!((x - 100.0 - (y - 100.0)).abs() < 1e-9, "45 degrees: dx == dy, got ({x}, {y})");
        let len = (x - 100.0).hypot(y - 100.0);
        assert!((len - 60.0_f64.hypot(50.0)).abs() < 1e-9, "length is kept");
    }

    #[test]
    fn straighten_stroke_flattens_a_wobbly_underline_onto_the_grid() {
        let wobbly: Vec<(f64, f64)> = (0..=40).map(|i| (50.0 + i as f64 * 5.0, 203.0 + (i % 3) as f64)).collect();
        let grid = SnapGrid { enabled: true, size: 10.0, offset: 0.0 };
        let page = (595.0, 842.0);

        // On the grid: same extent in x (the length), y on the nearest line.
        assert_eq!(straighten_stroke(&wobbly, Some(grid), page), Some(vec![(50.0, 200.0), (250.0, 200.0)]));
        // Without a grid it is straightened where it was drawn.
        let free = straighten_stroke(&wobbly, None, page).unwrap();
        assert_eq!((free[0].0, free[1].0), (50.0, 250.0));
        assert!(free[0].1 > 203.0 && free[0].1 < 205.0 && free[0].1 == free[1].1);

        // Drawn right to left, it still runs right to left.
        let reversed: Vec<(f64, f64)> = wobbly.iter().rev().copied().collect();
        assert_eq!(straighten_stroke(&reversed, Some(grid), page), Some(vec![(250.0, 200.0), (50.0, 200.0)]));
    }

    #[test]
    fn a_tap_fills_the_innermost_shape_and_keeps_what_is_inside_it_visible() {
        let layer = Uuid::new_v4();
        let layers = vec![Layer { id: layer, name: "Layer".into(), visible: true, locked: false }];
        let shape = |kind, (x0, y0, x1, y1), fill| Annotation {
            id: Uuid::new_v4(),
            layer,
            kind: AnnotationKind::Shape(ShapeAnnotation {
                shape: kind,
                x0,
                y0,
                x1,
                y1,
                color: Color::BLACK,
                width: 2.0,
                fill,
                corners: Vec::new(),
                dash: LineStyle::Solid,
            }),
        };
        let fill_of = |a: &Annotation| match &a.kind {
            AnnotationKind::Shape(s) => s.fill,
            _ => unreachable!(),
        };
        // Written first, then a box drawn round it, a circle in the box,
        // and a line across the box.
        let note = Annotation {
            id: Uuid::new_v4(),
            layer,
            kind: AnnotationKind::Stroke(StrokeAnnotation {
                points: Arc::from([(20.0, 20.0), (40.0, 25.0)]),
                color: Color::BLACK,
                width: 2.0,
                pressures: Arc::from([]),
                dash: LineStyle::Solid,
                dash_start: 0.0,
            }),
        };
        let boxed = shape(ShapeKind::Rectangle, (0.0, 0.0, 200.0, 200.0), ShapeFill::NONE);
        let circle = shape(ShapeKind::Ellipse, (100.0, 100.0, 180.0, 180.0), ShapeFill::NONE);
        let line = shape(ShapeKind::Line, (0.0, 0.0, 200.0, 200.0), ShapeFill::NONE);
        let page = vec![note.clone(), boxed.clone(), circle.clone(), line.clone()];
        let order = |list: &[Annotation]| list.iter().map(|a| a.id).collect::<Vec<_>>();

        // In the circle: the circle, not the box round it; it goes under
        // what crosses it (the box's outline is no fill to hide it).
        let filled = filled_at(&page, &layers, (140.0, 140.0), ShapeFill::SOLID).unwrap();
        assert_eq!(order(&filled), [note.id, circle.id, boxed.id, line.id]);
        assert_eq!(fill_of(&filled[1]), ShapeFill::SOLID);
        assert_eq!(fill_of(&filled[2]), ShapeFill::NONE);
        // Once more the same: nothing to do.
        assert!(filled_at(&filled, &layers, (140.0, 140.0), ShapeFill::SOLID).is_none());

        // In the box, beside the circle: the box, which goes under the
        // writing in it, while the filled circle stays above it.
        let both = filled_at(&filled, &layers, (60.0, 150.0), ShapeFill::LIGHT).unwrap();
        assert_eq!(order(&both), [boxed.id, note.id, circle.id, line.id]);
        assert_eq!(fill_of(&both[0]), ShapeFill::LIGHT);

        // Filled the other way round, the circle moves up over the box.
        let outer = filled_at(&page, &layers, (60.0, 150.0), ShapeFill::SOLID).unwrap();
        assert_eq!(order(&outer), [boxed.id, note.id, circle.id, line.id]);
        let low = vec![circle.clone(), outer[0].clone(), note.clone(), line.clone()];
        let inner = filled_at(&low, &layers, (140.0, 140.0), ShapeFill::SOLID).unwrap();
        assert_eq!(order(&inner), [boxed.id, circle.id, note.id, line.id]);

        // Outside everything, and on a line: nothing.
        assert!(filled_at(&page, &layers, (300.0, 300.0), ShapeFill::SOLID).is_none());
        let locked = vec![Layer { locked: true, ..layers[0].clone() }];
        assert!(filled_at(&page, &locked, (140.0, 140.0), ShapeFill::SOLID).is_none());
    }

    #[test]
    fn the_partial_eraser_cuts_strokes_and_turns_shapes_into_strokes() {
        let line = StrokeAnnotation {
            points: Arc::from([(0.0, 0.0), (100.0, 0.0)]),
            color: Color::BLACK,
            width: 2.0,
            pressures: Arc::from([0.2, 1.0]),
            dash: LineStyle::Dashed,
            dash_start: 0.0,
        };
        let pieces = erase_from_stroke(&line, (50.0, 0.0), 5.0);
        assert_eq!(pieces.len(), 2);
        let (left, right) = (&pieces[0], &pieces[1]);
        assert!(left.points.last().unwrap().0 < 44.5 && left.points.last().unwrap().0 > 40.0, "{:?}", left.points.last());
        assert!(right.points[0].0 > 55.5 && right.points[0].0 < 60.0);
        assert_eq!(left.points.len(), left.pressures.len(), "pressures follow the points");
        assert_eq!((left.dash, left.width), (LineStyle::Dashed, 2.0));
        // At an end, one piece; across it all, none.
        assert_eq!(erase_from_stroke(&line, (0.0, 0.0), 5.0).len(), 1);
        assert!(erase_from_stroke(&line, (50.0, 0.0), 80.0).is_empty());

        // A rectangle cut through one side: one stroke round the rest.
        let rect = ShapeAnnotation {
            shape: ShapeKind::Rectangle,
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 50.0,
            color: Color::BLACK,
            width: 2.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        };
        let outline = erasable_strokes(&AnnotationKind::Shape(rect)).remove(0);
        // Corners stay corners: points close together all the way round.
        assert!(outline.points.windows(2).all(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1) <= 2.0 + 1e-9));
        let pieces = erase_from_stroke(&outline, (50.0, 50.0), 5.0);
        assert_eq!(pieces.len(), 1, "one cut leaves one stroke round the rest");
        assert_eq!(pieces[0].points.first().unwrap().1, 50.0, "it starts and ends at the cut");
        assert_eq!(erase_from_stroke(&pieces[0], (50.0, 0.0), 5.0).len(), 2);
    }

    /// Which pixels of a 200 x 200 page are inked (dark), with `kinds`
    /// drawn on white.
    fn ink(kinds: &[AnnotationKind]) -> Vec<bool> {
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 200, 200).unwrap();
        let stride = surface.stride() as usize;
        {
            let c = cairo::Context::new(&surface).unwrap();
            c.set_source_rgb(1.0, 1.0, 1.0);
            let _ = c.paint();
            kinds.iter().for_each(|kind| draw_annotation(&c, kind));
        }
        surface.flush();
        let data = surface.data().unwrap();
        (0..200 * 200).map(|i| data[(i / 200) * stride + (i % 200) * 4 + 1] < 128).collect()
    }

    /// Erases `kind` bit by bit, as a moving eraser does, and checks that
    /// what is left away from the eraser looks as it did before.
    fn assert_erasing_moves_nothing(name: &str, kind: &AnnotationKind, path: &[(f64, f64)]) {
        const RADIUS: f64 = 5.0;
        let before = ink(std::slice::from_ref(kind));
        let mut left = erasable_strokes(kind);
        for &at in path {
            left = left.iter().flat_map(|s| erase_from_stroke(s, at, RADIUS)).collect();
        }
        let after = ink(&left.into_iter().map(AnnotationKind::Stroke).collect::<Vec<_>>());
        let (mut inked, mut moved) = (0, 0);
        for i in 0..before.len() {
            let (x, y) = ((i % 200) as f64 + 0.5, (i / 200) as f64 + 0.5);
            // Next to the cut, the round ends differ.
            if path.iter().all(|p| (p.0 - x).hypot(p.1 - y) > RADIUS + 8.0) {
                inked += usize::from(before[i]);
                moved += usize::from(before[i] != after[i]);
            }
        }
        assert!(inked > 100, "{name}: only {inked} pixels to compare");
        // A few pixels on the edges may round the other way.
        assert!(moved * 25 <= inked, "{name}: {moved} pixels changed of {inked}");
    }

    #[test]
    fn erasing_part_of_a_broken_line_leaves_its_dashes_where_they_were() {
        let wave: Arc<[(f64, f64)]> =
            (0..=36).map(|i| (10.0 + i as f64 * 5.0, 100.0 + 40.0 * (i as f64 * 0.275).sin())).collect();
        for dash in [LineStyle::Solid, LineStyle::Dashed, LineStyle::Dotted, LineStyle::DashDot] {
            for pressured in [false, true] {
                let stroke = AnnotationKind::Stroke(StrokeAnnotation {
                    points: wave.clone(),
                    color: Color::BLACK,
                    width: 4.0,
                    pressures: if pressured { wave.iter().map(|_| 0.8).collect() } else { Arc::default() },
                    dash,
                    dash_start: 0.0,
                });
                let name = format!("{dash:?} stroke, pressure {pressured}");
                // From the start along the line, then a second cut further on.
                let mut path: Vec<_> = (0..=8).map(|i| {
                    let t = i as f64 / 8.0;
                    (wave[0].0 + (wave[1].0 - wave[0].0) * t, wave[0].1 + (wave[1].1 - wave[0].1) * t)
                }).collect();
                path.push(wave[20]);
                assert_erasing_moves_nothing(&name, &stroke, &path);
            }
            for shape in [ShapeKind::Rectangle, ShapeKind::Ellipse, ShapeKind::Line, ShapeKind::Arrow] {
                // Drawn from the bottom right to the top left.
                let kind = AnnotationKind::Shape(ShapeAnnotation {
                    shape,
                    x0: 181.0,
                    y0: 163.0,
                    x1: 20.0,
                    y1: 30.0,
                    color: Color::BLACK,
                    width: 4.0,
                    fill: ShapeFill::NONE,
                    corners: Vec::new(),
                    dash,
                });
                let path: Vec<_> = match shape {
                    ShapeKind::Rectangle => (0..5).map(|i| (100.0 + i as f64 * 3.0, 30.0)).collect(),
                    ShapeKind::Ellipse => (0..5).map(|i| (95.0 + i as f64 * 3.0, 163.0)).collect(),
                    _ => (0..5).map(|i| (100.5 + i as f64 * 1.61, 96.5 + i as f64 * 1.33)).collect(),
                };
                assert_erasing_moves_nothing(&format!("{dash:?} {shape:?}"), &kind, &path);
            }
        }
    }

    #[test]
    fn nothing_unseen_is_left_in_a_gap_between_dashes() {
        // Width 4: dashes of 10, gaps of 12, so one gap is 10 to 22.
        let line = StrokeAnnotation {
            points: Arc::from([(0.0, 0.0), (21.0, 0.0)]),
            color: Color::BLACK,
            width: 4.0,
            pressures: Arc::default(),
            dash: LineStyle::Dashed,
            dash_start: 0.0,
        };
        assert!(erase_from_stroke(&line, (3.0, 0.0), 6.0).is_empty());
        let longer = StrokeAnnotation { points: Arc::from([(0.0, 0.0), (30.0, 0.0)]), ..line };
        let left = erase_from_stroke(&longer, (3.0, 0.0), 6.0);
        assert_eq!(left.len(), 1);
        assert!((left[0].dash_start - left[0].points[0].0).abs() < 1e-6, "it goes on where it was");
    }

    /// How many of the pixels along y = 50 from x = 10 to 190 are inked
    /// (dark), with `kind` drawn on white.
    fn inked_along_middle(kind: &AnnotationKind) -> usize {
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 200, 100).unwrap();
        let stride = surface.stride() as usize;
        {
            let c = cairo::Context::new(&surface).unwrap();
            c.set_source_rgb(1.0, 1.0, 1.0);
            let _ = c.paint();
            draw_annotation(&c, kind);
        }
        surface.flush();
        let data = surface.data().unwrap();
        (10..190).filter(|x| data[50 * stride + x * 4 + 1] < 128).count()
    }

    #[test]
    fn dashed_and_dotted_lines_leave_gaps_with_and_without_pressure() {
        let points: Arc<[(f64, f64)]> = (0..=18).map(|i| (10.0 + i as f64 * 10.0, 50.0)).collect();
        let stroke = |dash, pressured: bool| {
            AnnotationKind::Stroke(StrokeAnnotation {
                points: points.clone(),
                color: Color::BLACK,
                width: 4.0,
                pressures: if pressured { points.iter().map(|_| 0.8).collect() } else { Arc::default() },
                dash,
                dash_start: 0.0,
            })
        };
        for pressured in [false, true] {
            let solid = inked_along_middle(&stroke(LineStyle::Solid, pressured));
            assert!(solid >= 175, "solid, pressure {pressured}: {solid}");
            for dash in [LineStyle::Dashed, LineStyle::Dotted, LineStyle::DashDot] {
                let inked = inked_along_middle(&stroke(dash, pressured));
                assert!((30..solid * 3 / 4).contains(&inked), "{dash:?}, pressure {pressured}: {inked} of {solid}");
            }
        }
        // Shapes too.
        let line = |dash| {
            AnnotationKind::Shape(ShapeAnnotation {
                shape: ShapeKind::Line,
                x0: 10.0,
                y0: 50.0,
                x1: 190.0,
                y1: 50.0,
                color: Color::BLACK,
                width: 4.0,
                fill: ShapeFill::NONE,
                corners: Vec::new(),
                dash,
            })
        };
        assert!(inked_along_middle(&line(LineStyle::Dashed)) < inked_along_middle(&line(LineStyle::Solid)) * 3 / 4);
    }

    #[test]
    fn a_line_style_is_kept_and_old_strokes_load_solid() {
        let old = r#"{"points":[[1.0,2.0],[3.0,4.0]],"color":{"r":0.0,"g":0.0,"b":0.0,"a":1.0},"width":2.0}"#;
        let stroke: StrokeAnnotation = serde_json::from_str(old).unwrap();
        assert_eq!(stroke.dash, LineStyle::Solid);
        assert!(!serde_json::to_string(&stroke).unwrap().contains("dash"));
        let dotted = StrokeAnnotation { dash: LineStyle::Dotted, ..stroke.clone() };
        let back: StrokeAnnotation = serde_json::from_str(&serde_json::to_string(&dotted).unwrap()).unwrap();
        assert_eq!(back, dotted);
        assert_ne!(back, stroke);
    }

    /// Points along the closed polygon through `corners`, a little wobbly.
    fn traced(corners: &[(f64, f64)], closed: bool) -> Vec<(f64, f64)> {
        let mut out = Vec::new();
        let n = if closed { corners.len() } else { corners.len() - 1 };
        for i in 0..n {
            let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
            for k in 0..20 {
                let t = k as f64 / 20.0;
                let wobble = ((out.len() as f64) * 0.7).sin() * 1.5;
                out.push((a.0 + (b.0 - a.0) * t + wobble, a.1 + (b.1 - a.1) * t - wobble));
            }
        }
        out.push(if closed { corners[0] } else { corners[n] });
        out
    }

    fn held(points: &[(f64, f64)]) -> Option<ShapeAnnotation> {
        recognize_shape(points, None, (600.0, 800.0), Color::BLACK, 2.0)
    }

    #[test]
    fn a_held_stroke_becomes_a_line_at_any_angle() {
        let line = held(&traced(&[(100.0, 100.0), (250.0, 220.0)], false)).unwrap();
        assert_eq!(line.shape, ShapeKind::Line);
        assert!((line.x0 - 100.0).abs() < 3.0 && (line.y1 - 220.0).abs() < 3.0);
        // Nearly level, it is made level.
        let level = held(&traced(&[(100.0, 100.0), (300.0, 104.0)], false)).unwrap();
        assert_eq!(level.y0, level.y1);
    }

    #[test]
    fn a_held_closed_stroke_becomes_a_rectangle_or_triangle() {
        let rect = held(&traced(&[(100.0, 100.0), (300.0, 100.0), (300.0, 200.0), (100.0, 200.0)], true)).unwrap();
        assert_eq!(rect.shape, ShapeKind::Rectangle);
        assert!((rect.x0 - 100.0).abs() < 4.0 && (rect.y1 - 200.0).abs() < 4.0, "{rect:?}");
        let corners_near = |shape: &ShapeAnnotation, expected: &[(f64, f64)]| {
            assert_eq!(shape.shape, ShapeKind::Polygon);
            assert_eq!(shape.corners.len(), expected.len(), "{shape:?}");
            for corner in expected {
                let near = |p: &(f64, f64)| (p.0 - corner.0).hypot(p.1 - corner.1) < 8.0;
                assert!(shape.corners.iter().any(near), "{corner:?} in {shape:?}");
            }
        };
        let triangle = [(100.0, 300.0), (300.0, 300.0), (180.0, 120.0)];
        corners_near(&held(&traced(&triangle, true)).unwrap(), &triangle);
        // A square on its corner, and a parallelogram.
        let diamond = [(200.0, 100.0), (300.0, 200.0), (200.0, 300.0), (100.0, 200.0)];
        corners_near(&held(&traced(&diamond, true)).unwrap(), &diamond);
        let slanted = [(100.0, 100.0), (300.0, 200.0), (300.0, 340.0), (100.0, 240.0)];
        corners_near(&held(&traced(&slanted, true)).unwrap(), &slanted);
    }

    #[test]
    fn a_held_arrow_drawn_in_one_go_becomes_an_arrow() {
        // Shaft, one barb out and back, the other barb.
        let arrow = [(100.0, 300.0), (300.0, 200.0), (255.0, 196.0), (300.0, 200.0), (275.0, 238.0)];
        let shape = held(&traced(&arrow, false)).unwrap();
        assert_eq!(shape.shape, ShapeKind::Arrow);
        assert!((shape.x0 - 100.0).abs() < 4.0 && (shape.y1 - 200.0).abs() < 4.0, "{shape:?}");
        // Head first.
        let reversed: Vec<(f64, f64)> = arrow.iter().rev().copied().collect();
        let shape = held(&traced(&reversed, false)).unwrap();
        assert_eq!(shape.shape, ShapeKind::Arrow);
        assert!((shape.x0 - 100.0).abs() < 4.0, "the tail stays the tail: {shape:?}");
        // Both barbs on one side: not an arrow.
        let hook = [(100.0, 300.0), (300.0, 200.0), (255.0, 196.0), (300.0, 200.0), (262.0, 190.0)];
        assert!(held(&traced(&hook, false)).is_none_or(|s| s.shape != ShapeKind::Arrow));
    }

    #[test]
    fn a_held_round_stroke_becomes_an_ellipse_or_circle() {
        let ring = |rx: f64, ry: f64| -> Vec<(f64, f64)> {
            (0..=60)
                .map(|i| {
                    let a = i as f64 / 60.0 * std::f64::consts::TAU;
                    let wobble = 1.0 + (i as f64 * 1.3).sin() * 0.03;
                    (300.0 + rx * wobble * a.cos(), 300.0 + ry * wobble * a.sin())
                })
                .collect()
        };
        let ellipse = held(&ring(120.0, 60.0)).unwrap();
        assert_eq!(ellipse.shape, ShapeKind::Ellipse);
        assert!(((ellipse.x1 - ellipse.x0) - 240.0).abs() < 10.0);
        let circle = held(&ring(80.0, 76.0)).unwrap();
        assert_eq!(circle.shape, ShapeKind::Ellipse);
        assert_eq!(circle.x1 - circle.x0, circle.y1 - circle.y0);
    }

    #[test]
    fn a_held_scribble_or_small_mark_stays_a_stroke() {
        // Too small.
        assert!(held(&[(10.0, 10.0), (14.0, 12.0), (18.0, 10.0)]).is_none());
        // A zigzag, open.
        assert!(held(&traced(&[(100.0, 100.0), (150.0, 200.0), (200.0, 100.0), (250.0, 200.0)], false)).is_none());
        // A bow tie (four corners, crossing itself).
        assert!(held(&traced(&[(100.0, 100.0), (300.0, 300.0), (300.0, 100.0), (100.0, 300.0)], true)).is_none());
        // A star (many corners).
        let star: Vec<(f64, f64)> = (0..10)
            .map(|i| {
                let a = i as f64 / 10.0 * std::f64::consts::TAU;
                let r = if i % 2 == 0 { 150.0 } else { 60.0 };
                (300.0 + r * a.cos(), 300.0 + r * a.sin())
            })
            .collect();
        assert!(held(&traced(&star, true)).is_none());
    }

    #[test]
    fn a_polygon_moves_scales_and_turns_with_its_corners() {
        let triangle = ShapeAnnotation {
            shape: ShapeKind::Polygon,
            x0: 0.0,
            y0: 10.0,
            x1: 20.0,
            y1: 10.0,
            color: Color::BLACK,
            width: 1.0,
            fill: ShapeFill::NONE,
            corners: vec![(0.0, 10.0), (20.0, 10.0), (10.0, 0.0)],
            dash: LineStyle::Solid,
        };
        let kind = AnnotationKind::Shape(triangle.clone());
        assert_eq!(annotation_bounds(&kind), (0.0, 0.0, 20.0, 10.0));
        let AnnotationKind::Shape(moved) = translate_annotation(&kind, 5.0, 5.0) else { panic!() };
        assert_eq!(moved.corners[2], (15.0, 5.0));
        let AnnotationKind::Shape(scaled) = scale_annotation(&kind, (0.0, 0.0), 2.0, 2.0) else { panic!() };
        assert_eq!(scaled.corners[2], (20.0, 0.0));
        assert!(inside_shape(&triangle, 10.0, 8.0));
        assert!(!inside_shape(&triangle, 2.0, 2.0));
    }

    #[test]
    fn straighten_stroke_leaves_handwriting_alone() {
        let page = (595.0, 842.0);
        // Too short (the bar of a "t").
        let bar: Vec<(f64, f64)> = (0..=4).map(|i| (50.0 + i as f64 * 3.0, 100.0)).collect();
        assert_eq!(straighten_stroke(&bar, None, page), None);
        // Long, but a real diagonal.
        let diagonal: Vec<(f64, f64)> = (0..=20).map(|i| (50.0 + i as f64 * 5.0, 100.0 + i as f64 * 2.0)).collect();
        assert_eq!(straighten_stroke(&diagonal, None, page), None);
        // A loop.
        let wave: Vec<(f64, f64)> = (0..=40).map(|i| (50.0 + i as f64 * 5.0, 100.0 + ((i as f64) * 0.5).sin() * 20.0)).collect();
        assert_eq!(straighten_stroke(&wave, None, page), None);
    }

    fn tiny_png() -> Vec<u8> {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 8, 8).unwrap();
        {
            let c = cairo::Context::new(&surface).unwrap();
            c.set_source_rgb(0.1, 0.1, 0.1);
            let _ = c.paint();
        }
        let mut png = Vec::new();
        surface.write_to_png(&mut png).unwrap();
        png
    }

    #[test]
    fn image_annotation_renders_pixels_and_roundtrips() {
        let mut page = a4_page();
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Image(ImageAnnotation {
                x: 10.0,
                y: 10.0,
                width: 100.0,
                height: 100.0,
                bytes: tiny_png().into(),
                crop: None,
            }),
        });

        let mut cache = PageCache::default();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        drop(cache);
        surface.flush();
        let data = surface.data().unwrap();
        let non_white = data.iter().filter(|&&b| b != 0xFF).count();
        assert!(non_white > 0, "the embedded image should render as dark pixels");

        // The encoded bytes survive a save/load cycle verbatim.
        let doc = Document { source: None, extra_sources: Vec::new(), pages: vec![page], layers: vec![Layer::first()] };
        let path = std::env::temp_dir().join(format!("inkpdf-image-test-{}.inkpdf", Uuid::new_v4()));
        crate::engine::storage::save(&doc, &path).unwrap();
        let loaded = crate::engine::storage::load(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(doc, loaded);
    }

    #[test]
    fn text_box_that_is_only_math_still_renders_visibly() {
        // Regression: a formula never sets a color itself, so a box
        // whose *entire* content is a math span (no plain glyph rendered
        // first to set one) used to inherit whatever the page background was
        // last painted with and render white-on-white.
        let page = text_page(50.0, 50.0, "$\\alpha + \\beta$");
        let mut cache = PageCache::default();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        drop(cache);
        surface.flush();

        let data = surface.data().unwrap();
        let non_white = data.iter().filter(|&&b| b != 0xFF).count();
        assert!(non_white > 0, "a text box that's only a math span must still render visibly");
    }

    #[test]
    fn read_math_span_finds_inline_and_block_delimiters() {
        let glyphs = glyphs_of("a $x^2$ b");
        // "a " is 2 glyphs, then '$' at index 2.
        let (expr, consumed) = read_math_span(&glyphs, 2).expect("should find the closing $");
        assert_eq!(expr, "x^2");
        assert_eq!(consumed, "$x^2$".chars().count());

        let block = glyphs_of("$$E=mc^2$$");
        let (expr, consumed) = read_math_span(&block, 0).expect("should find the closing $$");
        assert_eq!(expr, "E=mc^2");
        assert_eq!(consumed, block.len());
    }

    #[test]
    fn read_math_span_rejects_unterminated_or_cross_line() {
        let glyphs = glyphs_of("a $unterminated");
        assert!(read_math_span(&glyphs, 2).is_none());

        let glyphs = glyphs_of("a $across\nlines$ b");
        assert!(read_math_span(&glyphs, 2).is_none(), "must not match across a newline");
    }

    #[test]
    fn text_with_math_renders_narrower_than_its_raw_source() {
        // "$\alpha$" (8 chars) renders as a single Greek letter - the
        // math-aware box should measure narrower than the plain glyph box.
        let glyphs = glyphs_of("$\\alpha$");
        let (plain_w, _) = measure_glyphs(TEXT_SIZE, &glyphs);
        let (math_w, _) = measure_glyphs_with_math(TEXT_SIZE, &glyphs);
        assert!(math_w < plain_w, "math_w={math_w} should be narrower than plain_w={plain_w}");
    }

    #[test]
    fn markdown_annotation_renders_pixels() {
        let mut page = a4_page();
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Markdown(MarkdownAnnotation {
                x: 50.0,
                y: 50.0,
                size: 16.0,
                source: "# Heading\n\nSome **bold** text and $\\frac{a}{b}$".to_string(),
            }),
        });
        let mut cache = PageCache::default();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        drop(cache);
        surface.flush();

        let data = surface.data().unwrap();
        let non_white = data.iter().filter(|&&b| b != 0xFF).count();
        assert!(non_white > 0, "markdown (incl. a fraction) should render as dark pixels");
    }

    #[test]
    fn latex_annotation_renders_pixels() {
        let mut page = a4_page();
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Latex(LatexAnnotation {
                x: 50.0,
                y: 50.0,
                size: 16.0,
                source: "\\frac{\\frac{a}{b}}{c}".to_string(),
            }),
        });
        let mut cache = PageCache::default();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        drop(cache);
        surface.flush();

        let data = surface.data().unwrap();
        let non_white = data.iter().filter(|&&b| b != 0xFF).count();
        assert!(non_white > 0, "a dedicated latex box (incl. a nested fraction) should render as dark pixels");
    }

    #[test]
    fn latex_resize_scales_bounds() {
        let small = annotation_bounds(&AnnotationKind::Latex(LatexAnnotation {
            x: 0.0,
            y: 0.0,
            size: 16.0,
            source: "\\frac{a}{b}".to_string(),
        }));
        let big = annotation_bounds(&AnnotationKind::Latex(LatexAnnotation {
            x: 0.0,
            y: 0.0,
            size: 32.0,
            source: "\\frac{a}{b}".to_string(),
        }));
        assert!(big.2 > small.2 && big.3 > small.3, "bumping the base size should scale the whole formula up");
    }

    #[test]
    fn export_pdf_writes_a_readable_multi_page_pdf() {
        let mut doc = Document::new();
        doc.pages.push(text_page(50.0, 50.0, "exported"));
        doc.pages.push(a4_page());

        let path = std::env::temp_dir().join(format!("inkpdf-export-test-{}.pdf", Uuid::new_v4()));
        render_document_to_pdf_local(&doc, &path).expect("export should succeed");

        let bytes = std::fs::read(&path).expect("exported file should be readable");
        std::fs::remove_file(&path).ok();
        assert!(!bytes.is_empty(), "exported PDF should not be empty");

        let pdf = PdfDocument::from_bytes(bytes.into()).expect("exported bytes should be a valid PDF");
        assert_eq!(pdf.n_pages(), 2, "one PDF page per document page");
        let (w, h) = pdf.page_size(0);
        assert!((w - A4.0).abs() < 0.5 && (h - A4.1).abs() < 0.5, "page size should match the document page");

        let mut surface = pdf.render_page_argb(0, 0, w.ceil() as i32, h.ceil() as i32, 1.0).expect("render should succeed");
        surface.flush();
        let data = surface.data().unwrap();
        let non_white = data.iter().filter(|&&b| b != 0xFF).count();
        assert!(non_white > 0, "the exported text annotation should show up when the PDF is re-rendered");
    }

    #[test]
    fn a_turned_pdf_page_exports_turned() {
        // A 100 x 200 pt PDF page with a black square in its top left corner.
        let path = std::env::temp_dir().join(format!("inkpdf-turn-test-{}.pdf", Uuid::new_v4()));
        {
            let surface = cairo::PdfSurface::new(100.0, 200.0, &path).unwrap();
            let c = cairo::Context::new(&surface).unwrap();
            c.rectangle(0.0, 0.0, 20.0, 20.0);
            c.fill().unwrap();
            c.show_page().unwrap();
            surface.finish();
        }
        let source: std::sync::Arc<[u8]> = std::fs::read(&path).unwrap().into();
        let mut doc = Document::new();
        doc.add_source(PdfSource { name: "turn.pdf".into(), bytes: source });
        doc.pages.push(Page {
            id: Uuid::new_v4(),
            kind: PageKind::Pdf { page_index: 0, source: 0, turns: 1 },
            width: 200.0,
            height: 100.0,
            margins: Margins::default(),
            annotations: Vec::new(),
        }.into());
        render_document_to_pdf_local(&doc, &path).expect("export should succeed");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();

        let pdf = PdfDocument::from_bytes(bytes.into()).unwrap();
        assert_eq!(pdf.page_size(0), (200.0, 100.0));
        let mut surface = pdf.render_page_argb(0, 0, 200, 100, 1.0).unwrap();
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let dark = |x: usize, y: usize| data[y * stride + x * 4] < 0x80;
        // Turned clockwise, the top left corner is now the top right.
        assert!(dark(190, 10));
        assert!(!dark(10, 10));
    }

    #[test]
    fn spawn_export_worker_writes_a_readable_pdf() {
        // End-to-end through the real sandboxed subprocess (not just the
        // local rendering function): spawns the actual compiled `inkpdf`
        // binary as an export worker, same as the app does for real.
        let mut doc = Document::new();
        doc.pages.push(text_page(50.0, 50.0, "sandboxed export"));

        let path = std::env::temp_dir().join(format!("inkpdf-export-worker-test-{}.pdf", Uuid::new_v4()));
        crate::engine::pdf_worker::spawn_export_worker(&doc, &path).expect("export worker should succeed");

        let bytes = std::fs::read(&path).expect("exported file should be readable");
        std::fs::remove_file(&path).ok();
        assert!(!bytes.is_empty(), "exported PDF should not be empty");

        let pdf = PdfDocument::from_bytes(bytes.into()).expect("exported bytes should be a valid PDF");
        assert_eq!(pdf.n_pages(), 1);
    }

    #[test]
    fn the_export_worker_puts_pictures_into_the_pdf() {
        let mut page = a4_page();
        let picture = |x: f64, bytes: std::sync::Arc<[u8]>| Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Image(ImageAnnotation { x, y: 50.0, width: 100.0, height: 100.0, bytes, crop: None }),
        };
        let red = png(20, 20, (1.0, 0.0, 0.0));
        page.annotations.push(picture(50.0, red.clone()));
        page.annotations.push(picture(200.0, png(20, 20, (0.0, 0.0, 1.0))));
        page.annotations.push(picture(350.0, red));
        let mut doc = Document::new();
        doc.pages.push(page);

        let path = std::env::temp_dir().join(format!("inkpdf-export-picture-test-{}.pdf", Uuid::new_v4()));
        crate::engine::pdf_worker::spawn_export_worker(&doc, &path).expect("export worker should succeed");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();

        let pdf = poppler::Document::from_bytes(&gtk::glib::Bytes::from_owned(bytes), None).unwrap();
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 600, 850).unwrap();
        pdf.page(0).unwrap().render(&cairo::Context::new(&surface).unwrap());
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let at = |x: usize| <[u8; 3]>::try_from(&data[100 * stride + x * 4..][..3]).unwrap();
        assert_eq!([at(100), at(250), at(400)], [[0, 0, 255], [255, 0, 0], [0, 0, 255]], "blue, green, red");
    }

    #[test]
    fn markdown_bounds_grow_with_more_lines() {
        let short = annotation_bounds(&AnnotationKind::Markdown(MarkdownAnnotation {
            x: 0.0,
            y: 0.0,
            size: 16.0,
            source: "one line".to_string(),
        }));
        let long = annotation_bounds(&AnnotationKind::Markdown(MarkdownAnnotation {
            x: 0.0,
            y: 0.0,
            size: 16.0,
            source: "# Title\n\nline one\nline two\nline three".to_string(),
        }));
        assert!(long.3 > short.3, "more lines/a heading should take more height");
    }

    #[test]
    fn fraction_needs_more_height_than_plain_text() {
        // A fraction stacks numerator/bar/denominator, so it must claim extra
        // ascent/descent beyond a plain single line of the same font size.
        let plain = text_page(0.0, 0.0, "a/b");
        let plain_h = annotation_bounds(&plain.annotations[0].kind).3;
        let frac = text_page(0.0, 0.0, "$\\frac{a}{b}$");
        let frac_h = annotation_bounds(&frac.annotations[0].kind).3;
        assert!(frac_h > plain_h, "fraction height {frac_h} should exceed a plain line's {plain_h}");
    }

    #[test]
    fn split_math_finds_inline_and_block_delimiters() {
        let parts = split_math("area is $\\pi r^2$ or $$E=mc^2$$ done");
        let plain: Vec<&str> =
            parts.iter().filter_map(|p| if let MathSplit::Plain(t) = p { Some(t.as_str()) } else { None }).collect();
        let math: Vec<&str> =
            parts.iter().filter_map(|p| if let MathSplit::Math(t) = p { Some(t.as_str()) } else { None }).collect();
        assert_eq!(plain, vec!["area is ", " or ", " done"]);
        assert_eq!(math, vec!["\\pi r^2", "E=mc^2"]);
    }

    #[test]
    fn prices_are_no_formulas() {
        let formulas = |text: &str| -> Vec<String> {
            let split = split_math(text).into_iter();
            split.filter_map(|part| if let MathSplit::Math(m) = part { Some(m) } else { None }).collect()
        };
        for text in ["kostet 5$ bis 10$ mehr", "5 $ bis 10 $ mehr", "$5 to $6", "von $ 5 bis $ 6", "$$$$", "$", "a$ b", "$5, $6 or $7"] {
            assert!(formulas(text).is_empty(), "{text}: {:?}", formulas(text));
        }
        for (text, formula) in [
            ("2$x$", "x"),
            ("gilt $ x^2 $ immer", " x^2 "),
            ("$x$, 5 mal", "x"),
            ("für 5$ gibt es $x$", "x"),
            ("$$ 5 + 5 $$", " 5 + 5 "),
        ] {
            assert_eq!(formulas(text), [formula], "{text}");
        }
    }

    #[test]
    fn markdown_leaves_formulas_and_code_as_they_are() {
        let pieces = |source: &str| -> Vec<Vec<String>> {
            let lines = parse_markdown_lines(source).into_iter();
            let piece = |p| match p {
                MdPiece::Run(run) => run.text,
                MdPiece::Math(source) => format!("<{source}>"),
            };
            lines.map(|line| line.pieces.into_iter().map(piece).collect()).collect()
        };
        assert_eq!(pieces("Es gilt $\\int_0^1 x\\,dx$ hier"), [["Es gilt ", "<\\int_0^1 x\\,dx>", " hier"]]);
        assert_eq!(pieces("$a_1 * b_1 * c_1$"), [["<a_1 * b_1 * c_1>"]]);
        assert_eq!(pieces("Es gilt $ x^2 $"), [["Es gilt ", "< x^2 >"]]);
        assert_eq!(pieces("kostet 5$ bis 10$ mehr").concat().concat(), "kostet 5$ bis 10$ mehr");
        assert_eq!(pieces("`echo $A$B`"), [["echo $A$B"]]);
        assert_eq!(pieces("```\nfoo $x$\n\nbar\n```\nend"), [["foo $x$"], [" "], ["bar"], ["end"]]);
    }

    #[test]
    fn split_math_treats_unterminated_dollar_as_plain() {
        // May come back as one or more Plain pieces - what matters is nothing
        // becomes Math and the text isn't lost or reordered.
        let parts = split_math("cost: $5 please");
        assert!(parts.iter().all(|p| matches!(p, MathSplit::Plain(_))));
        let joined: String = parts
            .iter()
            .map(|p| match p {
                MathSplit::Plain(t) => t.as_str(),
                MathSplit::Math(_) => unreachable!(),
            })
            .collect();
        assert_eq!(joined, "cost: $5 please");
    }

    #[test]
    fn parse_markdown_lines_scales_headings_and_flags_styles() {
        let lines = parse_markdown_lines("# Title\n**bold** and *italic*");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].size_scale, heading_scale(HeadingLevel::H1));
        let MdPiece::Run(title) = &lines[0].pieces[0] else { unreachable!() };
        assert_eq!(title.text, "Title");

        assert_eq!(lines[1].size_scale, 1.0);
        let bold_run = lines[1].pieces.iter().find_map(|p| match p {
            MdPiece::Run(r) if r.text.contains("bold") => Some(r),
            _ => None,
        });
        assert!(bold_run.is_some_and(|r| r.bold && !r.italic));
        let italic_run = lines[1].pieces.iter().find_map(|p| match p {
            MdPiece::Run(r) if r.text.contains("italic") => Some(r),
            _ => None,
        });
        assert!(italic_run.is_some_and(|r| r.italic && !r.bold));
    }

    #[test]
    fn parse_markdown_lines_list_items_get_prefixes() {
        let lines = parse_markdown_lines("- one\n- two\n\n1. first\n2. second");
        let bullets: Vec<&str> = lines.iter().filter_map(|l| l.prefix.as_deref()).collect();
        assert_eq!(bullets, vec!["\u{2022}", "\u{2022}", "1.", "2."]);
    }

    #[test]
    fn parse_markdown_lines_treats_bare_newline_as_hard_break() {
        // Unlike CommonMark's "soft break = space", a single Enter here is a
        // new line - this app's boxes never word-wrap.
        let lines = parse_markdown_lines("first\nsecond");
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn measure_grows_with_newlines() {
        let (_, one) = measure_glyphs(TEXT_SIZE, &glyphs_of("single line"));
        let (_, three) = measure_glyphs(TEXT_SIZE, &glyphs_of("line\ntwo\nthree"));
        assert!(three > one);
    }

    #[test]
    fn history_record_clears_redo_and_caps() {
        let mut h = History::default();
        h.redo.push(vec![a4_page()]); // stale redo
        h.record(vec![a4_page()]);
        assert_eq!(h.undo.len(), 1);
        assert!(h.redo.is_empty(), "recording a new change must invalidate redo");

        for _ in 0..(HISTORY_LIMIT + 10) {
            h.record(vec![a4_page()]);
        }
        assert_eq!(h.undo.len(), HISTORY_LIMIT, "undo stack is capped");
    }

    #[test]
    fn history_step_round_trips() {
        let mut h = History::default();
        // One recorded change: pages went from empty -> [page].
        h.record(vec![]);
        let current = vec![a4_page()];

        // Undo: restore empty, current pushed to redo.
        let undone = h.step(current.clone(), false).unwrap();
        assert!(undone.is_empty());
        assert!(h.undo.is_empty());
        assert_eq!(h.redo.len(), 1);

        // Redo: restore [page].
        let redone = h.step(undone, true).unwrap();
        assert_eq!(redone.len(), 1);
        assert_eq!(h.undo.len(), 1);
        assert!(h.redo.is_empty());

        // Nothing left to redo.
        assert!(h.step(redone, true).is_none());
    }

    #[test]
    fn highlighted_text_renders_marker_pixels() {
        let mut page = a4_page();
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Text(TextAnnotation {
                x: 50.0,
                y: 50.0,
                size: 32.0,
                runs: vec![TextRun {
                    text: "Hi".into(),
                    style: TextStyle {
                        highlight: Some(Color { r: 1.0, g: 0.9, b: 0.2, a: 1.0 }),
                        ..Default::default()
                    },
                }],
            }),
        });
        let mut cache = PageCache::default();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        drop(cache);
        surface.flush();

        // ARgb32 is BGRA in memory; look for a pixel that is strongly yellow
        // (high red + green, low blue) — the marker fill behind the glyphs.
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let mut found = false;
        for row in data.chunks_exact(stride) {
            for px in row.chunks_exact(4) {
                let (b, g, r) = (px[0], px[1], px[2]);
                if r > 200 && g > 180 && b < 120 {
                    found = true;
                }
            }
        }
        assert!(found, "marker highlight should paint yellow pixels");
    }

    #[test]
    fn dist_point_segment_cases() {
        let (a, b) = ((0.0, 0.0), (2.0, 0.0));
        assert!(dist_point_segment(1.0, 0.0, a, b) < 1e-9); // on segment
        assert!((dist_point_segment(1.0, 3.0, a, b) - 3.0).abs() < 1e-9); // perpendicular
        assert!((dist_point_segment(5.0, 0.0, a, b) - 3.0).abs() < 1e-9); // past end -> endpoint
    }

    #[test]
    fn annotation_bounds_covers_all_kinds() {
        let stroke = AnnotationKind::Stroke(StrokeAnnotation {
            points: Arc::from([(2.0, 5.0), (8.0, 1.0), (4.0, 9.0)]),
            color: Color::BLACK,
            width: 2.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        });
        assert_eq!(annotation_bounds(&stroke), (2.0, 1.0, 6.0, 8.0));

        // Reversed corners (x1 < x0, y1 < y0) still normalize to a positive box.
        let shape = AnnotationKind::Shape(ShapeAnnotation {
            shape: ShapeKind::Rectangle,
            x0: 10.0,
            y0: 10.0,
            x1: 3.0,
            y1: 4.0,
            color: Color::BLACK,
            width: 1.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        });
        assert_eq!(annotation_bounds(&shape), (3.0, 4.0, 7.0, 6.0));

        let text = AnnotationKind::Text(TextAnnotation { x: 5.0, y: 7.0, size: 16.0, runs: vec![] });
        let (x, y, _, _) = annotation_bounds(&text);
        assert_eq!((x, y), (5.0, 7.0));

        let image = AnnotationKind::Image(ImageAnnotation {
            x: 3.0,
            y: 4.0,
            width: 20.0,
            height: 10.0,
            bytes: Vec::new().into(),
            crop: None,
        });
        assert_eq!(annotation_bounds(&image), (3.0, 4.0, 20.0, 10.0));
        let moved = translate_annotation(&image, 2.0, -1.0);
        assert_eq!(annotation_bounds(&moved), (5.0, 3.0, 20.0, 10.0));
        // Images are deliberately not erasable (like text boxes).
        assert!(!eraser_hits(&image, 4.0, 5.0, 50.0));
    }

    #[test]
    fn a_page_fits_the_view_whatever_its_format() {
        let view = (1200.0, 832.0);
        // Upright, its height counts; lying, its width.
        assert_eq!(fitting_zoom(Fit::Page, (500.0, 800.0), view, 100.0), 1.0);
        assert_eq!(fitting_zoom(Fit::Page, (2000.0, 800.0), view, 100.0), 0.5);
        assert_eq!(fitting_zoom(Fit::Width, (500.0, 800.0), view, 100.0), 2.0);
        assert_eq!(fitting_zoom(Fit::Width, (500.0, 800.0), (50.0, 50.0), 100.0), MIN_ZOOM);
        assert_eq!(fitting_zoom(Fit::Page, (1.0, 1.0), view, 100.0), MAX_ZOOM);
    }

    #[test]
    fn arrow_keys_move_no_further_than_the_edge() {
        let page = (100.0, 200.0);
        let bounds = (10.0, 20.0, 30.0, 40.0);
        assert_eq!(nudge(bounds, (1.0, 0.0), page), (1.0, 0.0));
        assert_eq!(nudge(bounds, (-50.0, 0.0), page), (-10.0, 0.0));
        assert_eq!(nudge(bounds, (0.0, 500.0), page), (0.0, 140.0));
        // Beyond the edge: only back, and not along the other axis.
        let out = (-5.0, 20.0, 30.0, 40.0);
        assert_eq!(nudge(out, (-1.0, 0.0), page), (0.0, 0.0));
        assert_eq!(nudge(out, (1.0, 0.0), page), (1.0, 0.0));
        assert_eq!(nudge(out, (0.0, 1.0), page), (0.0, 1.0));
    }

    #[test]
    fn copies_go_beside_what_is_there_and_stay_on_the_page() {
        let page = (600.0, 800.0);
        let view = Some((0.0, 0.0, 600.0, 400.0));
        let mark = (100.0, 100.0, 50.0, 20.0);
        let shift = |place, there: &[_], view| shift_for(&[mark], there, page, place, view, None);
        // Where it was, on a page without it.
        assert_eq!(shift(Place::InView, &[], view), (0.0, 0.0));
        // Beside it, and beside the copy from before.
        assert_eq!(shift(Place::Beside, &[mark], view), (12.0, 12.0));
        assert_eq!(shift(Place::Beside, &[mark, (112.0, 112.0, 50.0, 20.0)], view), (24.0, 24.0));
        // That is out of view: in the middle of what is in view.
        assert_eq!(shift(Place::InView, &[], Some((0.0, 400.0, 600.0, 400.0))), (175.0, 490.0));
        // Around the pointer, but not off the page.
        assert_eq!(shift(Place::Around((300.0, 300.0)), &[], view), (175.0, 190.0));
        assert_eq!(shift(Place::Around((599.0, 1.0)), &[], view), (450.0, -100.0));
        // In the corner there is nowhere left to go; bigger than the page
        // it starts at the edge.
        let corner = (550.0, 780.0, 50.0, 20.0);
        assert_eq!(shift_for(&[corner], &[corner], page, Place::Beside, view, None), (0.0, 0.0));
        let big = (10.0, 10.0, 900.0, 900.0);
        assert_eq!(shift_for(&[big], &[big], page, Place::Beside, view, None), (-10.0, -10.0));
        // On the grid it stays on it.
        let grid = Some(SnapGrid::default());
        assert_eq!(shift_for(&[mark], &[mark], page, Place::Beside, view, grid), (10.0, 10.0));
        assert_eq!(shift_for(&[mark], &[], page, Place::Around((301.0, 303.0)), view, grid), (180.0, 190.0));
    }

    #[test]
    fn copied_objects_come_back_from_the_clipboard_the_same() {
        let mut marks = text_page(10.0, 20.0, "Hello").annotations.clone();
        marks.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::new_v4(),
            kind: AnnotationKind::Image(ImageAnnotation {
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0,
                bytes: Arc::from([1, 2, 3]),
                crop: None,
            }),
        });
        let bytes = marks_to_bytes(marks.clone()).unwrap();
        assert_eq!(marks_from_bytes(&bytes).unwrap(), marks);
        assert_eq!(marks_text(&marks), "Hello");
        assert!(marks_from_bytes(b"something else").is_err());
    }

    #[test]
    fn translate_annotation_shifts_every_kind() {
        let stroke = AnnotationKind::Stroke(StrokeAnnotation {
            points: Arc::from([(1.0, 1.0), (2.0, 2.0)]),
            color: Color::BLACK,
            width: 2.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        });
        let AnnotationKind::Stroke(s) = translate_annotation(&stroke, 10.0, -1.0) else {
            unreachable!()
        };
        assert_eq!(*s.points, [(11.0, 0.0), (12.0, 1.0)]);

        let shape = AnnotationKind::Shape(ShapeAnnotation {
            shape: ShapeKind::Line,
            x0: 0.0,
            y0: 0.0,
            x1: 5.0,
            y1: 5.0,
            color: Color::BLACK,
            width: 1.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        });
        let AnnotationKind::Shape(s) = translate_annotation(&shape, 2.0, 3.0) else {
            unreachable!()
        };
        assert_eq!((s.x0, s.y0, s.x1, s.y1), (2.0, 3.0, 7.0, 8.0));
    }

    #[test]
    fn clamp_translate_keeps_box_on_page() {
        // Box at (70, 70) sized 20x20 on a 100x100 page: 10pt of headroom right/down.
        let (dx, dy) = clamp_translate(70.0, 70.0, 20.0, 20.0, 50.0, 50.0, 100.0, 100.0);
        assert_eq!((dx, dy), (10.0, 10.0));
        // Moving far left/up clamps to exactly reach the page's left/top edge.
        let (dx, dy) = clamp_translate(70.0, 70.0, 20.0, 20.0, -200.0, -200.0, 100.0, 100.0);
        assert_eq!((dx, dy), (-70.0, -70.0));
    }

    #[test]
    fn union_bounds_covers_the_whole_group() {
        let a = AnnotationKind::Shape(ShapeAnnotation {
            shape: ShapeKind::Rectangle,
            x0: 0.0,
            y0: 0.0,
            x1: 5.0,
            y1: 5.0,
            color: Color::BLACK,
            width: 1.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        });
        let b = AnnotationKind::Stroke(StrokeAnnotation {
            points: Arc::from([(10.0, 10.0), (20.0, 15.0)]),
            color: Color::BLACK,
            width: 1.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        });
        assert_eq!(union_bounds(&[a, b]), (0.0, 0.0, 20.0, 15.0));
        assert_eq!(union_bounds(&[]), (0.0, 0.0, 0.0, 0.0));
    }

    #[test]
    fn rects_intersect_cases() {
        assert!(rects_intersect((0.0, 0.0, 10.0, 10.0), (5.0, 5.0, 10.0, 10.0)), "overlapping");
        assert!(!rects_intersect((0.0, 0.0, 10.0, 10.0), (10.0, 10.0, 5.0, 5.0)), "touching edges only");
        assert!(!rects_intersect((0.0, 0.0, 10.0, 10.0), (20.0, 20.0, 5.0, 5.0)), "far apart");
    }

    #[test]
    fn point_in_polygon_cases() {
        // A concave "C"-ish shape, so an interior test actually exercises the
        // ray-casting logic rather than a trivial convex bounding box.
        let star = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (5.0, 3.0), (0.0, 10.0)];
        assert!(point_in_polygon((5.0, 1.0), &star), "inside the wide top part");
        assert!(!point_in_polygon((5.0, 8.0), &star), "inside the concave notch, not the shape");
        assert!(!point_in_polygon((20.0, 20.0), &star), "well outside");
        assert!(!point_in_polygon((5.0, 5.0), &[(0.0, 0.0), (1.0, 1.0)]), "degenerate (<3 points) polygon");
    }

    #[test]
    fn eraser_hits_strokes_and_shapes_not_text() {
        let stroke = AnnotationKind::Stroke(StrokeAnnotation {
            points: Arc::from([(0.0, 0.0), (10.0, 0.0)]),
            color: Color::BLACK,
            width: 2.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        });
        assert!(eraser_hits(&stroke, 5.0, 1.0, 1.0), "within radius+halfwidth");
        assert!(!eraser_hits(&stroke, 5.0, 10.0, 1.0), "too far");

        let rect = AnnotationKind::Shape(ShapeAnnotation {
            shape: ShapeKind::Rectangle,
            x0: 0.0,
            y0: 0.0,
            x1: 10.0,
            y1: 10.0,
            color: Color::BLACK,
            width: 1.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        });
        assert!(eraser_hits(&rect, 0.0, 5.0, 1.0), "on the left edge");
        assert!(!eraser_hits(&rect, 5.0, 5.0, 1.0), "interior, not on the outline");

        let text = AnnotationKind::Text(TextAnnotation {
            x: 0.0,
            y: 0.0,
            size: 16.0,
            runs: vec![],
        });
        assert!(!eraser_hits(&text, 0.0, 0.0, 100.0), "eraser never removes text");
    }

    #[test]
    fn stroke_renders_dark_pixels() {
        let mut page = a4_page();
        page.annotations.push(Annotation {
            id: Uuid::new_v4(),
            layer: Uuid::nil(),
            kind: AnnotationKind::Stroke(StrokeAnnotation {
                points: Arc::from([(10.0, 10.0), (200.0, 200.0)]),
                color: Color::BLACK,
                width: 4.0,
                pressures: Arc::default(),
                dash: LineStyle::Solid,
                dash_start: 0.0,
            }),
        });
        let mut cache = PageCache::default();
        let (pw, ph) = (A4.0.ceil() as i32, A4.1.ceil() as i32);
        let mut surface = page_surface(None, &mut cache, 0, &page, &[], 1.0, pw, ph).unwrap();
        drop(cache);
        surface.flush();

        let data = surface.data().unwrap();
        let dark = data.iter().filter(|&&b| b < 0x40).count();
        assert!(dark > 0, "the stroke should paint dark pixels");
    }

    #[test]
    fn a_filled_shape_is_painted_and_erased_inside_a_line_never() {
        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        let rect = ShapeAnnotation {
            shape: ShapeKind::Rectangle,
            x0: 10.0,
            y0: 10.0,
            x1: 110.0,
            y1: 110.0,
            color: red,
            width: 2.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        };
        // The green channel at the middle, over white: 255 unfilled.
        let middle_green = |s: &ShapeAnnotation| {
            let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 120, 120).unwrap();
            let stride = surface.stride() as usize;
            {
                let c = cairo::Context::new(&surface).unwrap();
                c.set_source_rgb(1.0, 1.0, 1.0);
                let _ = c.paint();
                draw_shape(&c, s);
            }
            surface.flush();
            let data = surface.data().unwrap();
            data[60 * stride + 60 * 4 + 1]
        };
        let light = ShapeAnnotation { fill: ShapeFill::LIGHT, ..rect.clone() };
        let solid = ShapeAnnotation { fill: ShapeFill::SOLID, ..rect.clone() };
        let ellipse = ShapeAnnotation { shape: ShapeKind::Ellipse, ..solid.clone() };
        assert_eq!(middle_green(&rect), 255);
        assert!((195..=210).contains(&middle_green(&light)), "light: faint, {}", middle_green(&light));
        assert_eq!(middle_green(&solid), 0);
        assert_eq!(middle_green(&ellipse), 0);
        let green = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
        let other = ShapeAnnotation { fill: ShapeFill { color: Some(green), ..ShapeFill::SOLID }, ..rect.clone() };
        assert_eq!(middle_green(&other), 255, "filled in a color of its own");

        let erased_at_middle = |s: &ShapeAnnotation| eraser_hits(&AnnotationKind::Shape(s.clone()), 60.0, 60.0, 3.0);
        assert!(!erased_at_middle(&rect));
        assert!(erased_at_middle(&light) && erased_at_middle(&ellipse));
        // Near the ellipse's bounding box corner is outside it.
        assert!(!eraser_hits(&AnnotationKind::Shape(ellipse.clone()), 14.0, 14.0, 1.0));
        let line = ShapeAnnotation { shape: ShapeKind::Line, x1: 110.0, y1: 10.0, ..solid.clone() };
        assert!(!line.filled());
    }

    #[test]
    fn restyling_dashes_the_pens_strokes_but_not_the_highlighters() {
        let pen = highlight_stroke((0.0, 0.0, 50.0, 4.0), Color::BLACK);
        let marker = highlight_stroke((0.0, 0.0, 50.0, 4.0), Color { a: 0.35, ..Color::BLACK });
        let dashed = |s: &StrokeAnnotation| {
            let change = Restyle { dash: Some(LineStyle::Dashed), ..Default::default() };
            line_style(&restyle_kind(&AnnotationKind::Stroke(s.clone()), change))
        };
        assert_eq!(dashed(&pen), Some(LineStyle::Dashed));
        assert_eq!(dashed(&marker), None);
        let kept = restyle_kind(&AnnotationKind::Stroke(marker.clone()), Restyle { dash: Some(LineStyle::Dotted), ..Default::default() });
        assert_eq!(kept, AnnotationKind::Stroke(marker));
    }

    #[test]
    fn restyling_fills_rectangles_and_ellipses_but_not_lines() {
        let rect = ShapeAnnotation {
            shape: ShapeKind::Rectangle,
            x0: 0.0,
            y0: 0.0,
            x1: 10.0,
            y1: 10.0,
            color: Color::BLACK,
            width: 2.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        };
        let line = ShapeAnnotation { shape: ShapeKind::Line, ..rect.clone() };
        let fill_of = |s: &ShapeAnnotation| match restyle_kind(&AnnotationKind::Shape(s.clone()), Restyle { fill: Some(FillChange::Opacity(1.0)), ..Default::default() }) {
            AnnotationKind::Shape(s) => s.fill,
            _ => unreachable!(),
        };
        assert_eq!(fill_of(&rect), ShapeFill::SOLID);
        assert_eq!(fill_of(&line), ShapeFill::NONE, "an unchanged line is no undo step");

        // A color of its own stays when the outline gets another one, and
        // shows at once on an unfilled shape; without one it goes along.
        let (red, blue) = (Color { r: 1.0, ..Color::BLACK }, Color { b: 1.0, ..Color::BLACK });
        let restyled = |s: &ShapeAnnotation, color, fill| match restyle_kind(&AnnotationKind::Shape(s.clone()), Restyle { color, fill, ..Default::default() }) {
            AnnotationKind::Shape(s) => s,
            _ => unreachable!(),
        };
        let filled = restyled(&rect, None, Some(FillChange::Color(Some(red))));
        assert_eq!((filled.fill, filled.color), (ShapeFill { color: Some(red), ..ShapeFill::LIGHT }, Color::BLACK));
        let recolored = restyled(&filled, Some(blue), Some(FillChange::Opacity(0.7)));
        assert_eq!((recolored.fill, recolored.color), (ShapeFill { color: Some(red), opacity: 0.7 }, blue));
        assert_eq!(restyled(&recolored, None, Some(FillChange::Color(None))).fill, ShapeFill { color: None, opacity: 0.7 });
    }

    #[test]
    fn ellipse_shape_does_not_touch_its_bounding_box_corner() {
        // A rectangle's outline passes through every corner of its own bounding
        // box; an ellipse's outline never does. If both render identically
        // (the "everything looks like a rectangle" bug report), this would fail.
        let rect = ShapeAnnotation {
            shape: ShapeKind::Rectangle,
            x0: 10.0,
            y0: 10.0,
            x1: 110.0,
            y1: 110.0,
            color: Color::BLACK,
            width: 2.0,
            fill: ShapeFill::NONE,
            corners: Vec::new(),
            dash: LineStyle::Solid,
        };
        let ellipse = ShapeAnnotation { shape: ShapeKind::Ellipse, ..rect.clone() };

        let corner_is_dark = |s: &ShapeAnnotation| {
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 120, 120).unwrap();
            let stride = surface.stride() as usize;
            {
                let c = cairo::Context::new(&surface).unwrap();
                c.set_source_rgb(1.0, 1.0, 1.0);
                let _ = c.paint();
                draw_shape(&c, s);
            }
            surface.flush();
            let data = surface.data().unwrap();
            // BGRA-ish premultiplied data; sample right at the top-left corner (10,10).
            let idx = (10 * stride) + 10 * 4;
            data[idx] < 0x80
        };

        assert!(corner_is_dark(&rect), "a rectangle's outline reaches its own corner");
        assert!(!corner_is_dark(&ellipse), "an ellipse's outline must NOT reach its bounding box corner");
    }
}
