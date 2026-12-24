use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const FILE_EXTENSION: &str = "inkpdf";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Color {
    pub const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    pub const BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
}

impl Default for Color {
    fn default() -> Self {
        Color::BLACK
    }
}

fn default_font() -> String {
    "Sans".to_string()
}

/// Visual style of a text span: color, font family, optional highlight, and
/// bold/italic/underline/strikethrough. New fields carry serde defaults so older
/// `.inkpdf` files (which only stored `color`) still load.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TextStyle {
    #[serde(default)]
    pub color: Color,
    #[serde(default = "default_font")]
    pub font: String,
    #[serde(default)]
    pub highlight: Option<Color>,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub strikethrough: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            font: default_font(),
            highlight: None,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
        }
    }
}

/// Default blank-page size in PDF points (A4), used when no page exists to match.
pub const A4: (f64, f64) = (595.0, 842.0);

/// Background ruling drawn on a blank page.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub enum PagePattern {
    #[default]
    Plain,
    Grid,
    Dotted,
    Lined,
}

/// The longest side a page may have, in points (35 m).
const MAX_PAGE_SIDE: f64 = 100_000.0;

/// Default spacing (in PDF points) between grid lines / dots / ruled lines.
pub const DEFAULT_PATTERN_SPACING: f64 = 20.0;

fn default_pattern_spacing() -> f64 {
    DEFAULT_PATTERN_SPACING
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum PageKind {
    /// Page `page_index` of one of the document's embedded PDFs: `source` 0
    /// is `Document::source`, `n` > 0 is `Document::extra_sources[n - 1]`
    /// (see `Document::sources`). Files written before PDFs could be
    /// inserted have no `source` field, which reads as 0.
    Pdf {
        page_index: usize,
        #[serde(default, skip_serializing_if = "is_zero")]
        source: usize,
        /// How many quarter turns clockwise the PDF page is shown turned
        /// (0-3). `Page::width`/`height` are the turned size.
        #[serde(default, skip_serializing_if = "is_zero")]
        turns: usize,
    },
    Blank {
        color: Color,
        #[serde(default)]
        pattern: PagePattern,
        #[serde(default = "default_pattern_spacing")]
        pattern_spacing: f64,
    },
}

/// A run of text sharing one style.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TextRun {
    pub text: String,
    #[serde(flatten)]
    pub style: TextStyle,
}

/// A text box: `runs` hold styled spans (so different passages can differ in
/// color, font, highlight, or weight).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TextAnnotation {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub runs: Vec<TextRun>,
}

/// A freehand pen stroke: a polyline in page points.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StrokeAnnotation {
    /// Shared, never changed in place: an undo snapshot of the page then
    /// costs a pointer per stroke, not a copy of every point.
    pub points: Arc<[(f64, f64)]>,
    pub color: Color,
    pub width: f64,
    /// Pen pressure (0..1) at each point, for a stroke drawn with pressure
    /// sensitivity on; empty for one of even width (and in files written
    /// before pressure existed). Only used when it matches `points` in
    /// length.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub pressures: Arc<[f64]>,
    /// Solid, dashed or dotted. Missing in files from before line styles.
    #[serde(default, skip_serializing_if = "LineStyle::is_solid")]
    pub dash: LineStyle,
    /// How far into the line style's pattern the stroke begins, in points:
    /// for what the partial eraser left of a longer one, how far along that
    /// one it began, so its dashes stay where they were.
    #[serde(default, skip_serializing_if = "is_zero_length")]
    pub dash_start: f64,
}

/// How a stroke or shape outline is drawn: solid, or broken into dashes
/// and/or dots, sized by its width.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LineStyle {
    #[default]
    Solid,
    Dashed,
    Dotted,
    DashDot,
}

impl LineStyle {
    pub fn is_solid(&self) -> bool {
        *self == LineStyle::Solid
    }

    /// The on and off lengths for a line `width` wide drawn with round
    /// caps (which add half the width to either end of each dash, and
    /// make a dash of no length a dot). Empty for a solid line.
    pub fn pattern(self, width: f64) -> Vec<f64> {
        let unit = width.max(1.0);
        match self {
            LineStyle::Solid => Vec::new(),
            LineStyle::Dashed => vec![2.5 * unit, 3.0 * unit],
            // A dot is a dash of (almost) no length: cairo leaves out one of
            // none at all in the middle of a pattern.
            LineStyle::Dotted => vec![0.0, 2.5 * unit],
            LineStyle::DashDot => vec![4.0 * unit, 2.5 * unit, 0.01, 2.5 * unit],
        }
    }
}

fn is_zero_length(length: &f64) -> bool {
    *length == 0.0
}

fn is_empty<T>(list: &Arc<[T]>) -> bool {
    list.is_empty()
}

/// Whether two shared lists hold the same: at once if they are one and
/// the same (as in a page and its undo snapshot, or a document and the
/// copy it was saved as), else item by item.
fn same<T: PartialEq>(a: &Arc<[T]>, b: &Arc<[T]>) -> bool {
    Arc::ptr_eq(a, b) || a == b
}

// Compared often (has the document changed since it was saved? did this
// page change?), so the big shared parts are compared by identity first.
impl PartialEq for StrokeAnnotation {
    fn eq(&self, other: &Self) -> bool {
        self.color == other.color
            && self.width == other.width
            && same(&self.points, &other.points)
            && same(&self.pressures, &other.pressures)
            && self.dash == other.dash
            && self.dash_start == other.dash_start
    }
}

impl PartialEq for ImageAnnotation {
    fn eq(&self, other: &Self) -> bool {
        (self.x, self.y, self.width, self.height) == (other.x, other.y, other.width, other.height)
            && self.crop == other.crop
            && same(&self.bytes, &other.bytes)
    }
}

impl PartialEq for PdfSource {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && same(&self.bytes, &other.bytes)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum ShapeKind {
    Rectangle,
    Ellipse,
    Line,
    /// A line from (x0, y0) with an arrowhead at (x1, y1).
    Arrow,
    /// A closed shape with straight sides through its `corners` (a
    /// triangle, a tilted square); (x0, y0)-(x1, y1) is their box.
    Polygon,
}

impl ShapeKind {
    /// Whether the shape is closed, and so can be filled.
    pub fn closed(self) -> bool {
        matches!(self, ShapeKind::Rectangle | ShapeKind::Ellipse | ShapeKind::Polygon)
    }
}

/// How a closed shape (rectangle, ellipse) is filled.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
#[serde(from = "FillRecord", into = "FillRecord")]
pub struct ShapeFill {
    /// How much it covers what is under it, as a share of its color's own
    /// opacity: 0 for no fill, up to 1.
    pub opacity: f64,
    /// `None`: the outline's color, whichever that is.
    pub color: Option<Color>,
}

/// A change to one side of a fill, leaving the other as it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FillChange {
    Opacity(f64),
    Color(Option<Color>),
}

impl ShapeFill {
    pub const NONE: Self = Self { opacity: 0.0, color: None };
    /// Faint enough to read what is under it.
    pub const LIGHT: Self = Self { opacity: 0.2, color: None };
    pub const SOLID: Self = Self { opacity: 1.0, color: None };

    pub fn is_none(&self) -> bool {
        self.opacity <= 0.0
    }

    /// The fill after `change`. A color given to one that covers nothing
    /// makes it a light one, for the color to show.
    pub fn with(self, change: FillChange) -> Self {
        match change {
            FillChange::Opacity(opacity) => Self { opacity, ..self },
            FillChange::Color(color) if color.is_some() && self.is_none() => Self { color, ..Self::LIGHT },
            FillChange::Color(color) => Self { color, ..self },
        }
    }
}

/// The three fills there were up to version 0.2.0.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FillName {
    #[default]
    None,
    Light,
    Solid,
}

impl FillName {
    fn opacity(self) -> f64 {
        match self {
            FillName::None => ShapeFill::NONE.opacity,
            FillName::Light => ShapeFill::LIGHT.opacity,
            FillName::Solid => ShapeFill::SOLID.opacity,
        }
    }

    fn is_none(&self) -> bool {
        *self == FillName::None
    }
}

/// A fill as it is written: the nearest of the three old ones, which is
/// what older versions show, and beside it what that doesn't say.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
#[serde(default)]
pub struct FillRecord {
    #[serde(skip_serializing_if = "FillName::is_none")]
    pub fill: FillName,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_opacity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<Color>,
}

impl From<ShapeFill> for FillRecord {
    fn from(fill: ShapeFill) -> Self {
        let name = match fill.opacity {
            o if o <= 0.0 => FillName::None,
            o if o < 0.6 => FillName::Light,
            _ => FillName::Solid,
        };
        Self {
            fill: name,
            fill_opacity: (fill.opacity != name.opacity()).then_some(fill.opacity),
            fill_color: fill.color,
        }
    }
}

impl From<FillRecord> for ShapeFill {
    fn from(record: FillRecord) -> Self {
        Self {
            opacity: record.fill_opacity.unwrap_or(record.fill.opacity()).clamp(0.0, 1.0),
            color: record.fill_color,
        }
    }
}

/// A shape defined by two corner points (page points); a polygon also
/// by its `corners`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ShapeAnnotation {
    pub shape: ShapeKind,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub color: Color,
    pub width: f64,
    /// Lines are never filled. Written as a `FillRecord`'s fields, which
    /// are missing in files from before fills existed.
    #[serde(flatten)]
    pub fill: ShapeFill,
    /// A polygon's corners, in order; the other shapes have none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corners: Vec<(f64, f64)>,
    #[serde(default, skip_serializing_if = "LineStyle::is_solid")]
    pub dash: LineStyle,
}

impl ShapeAnnotation {
    /// Whether the shape is drawn with a fill: a closed one with a fill set.
    pub fn filled(&self) -> bool {
        !self.fill.is_none() && self.shape.closed()
    }
}

/// A Markdown (+ a basic LaTeX-math subset) box: `source` is the raw text
/// typed by the user; it is parsed and laid out fresh on every render rather
/// than storing pre-rendered output.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MarkdownAnnotation {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub source: String,
}

/// A box dedicated to a single LaTeX-math expression (no `$...$` delimiters
/// needed - the whole box is math mode). `source` may contain several
/// newline-separated expressions, stacked. Same basic subset as Markdown's
/// inline math (see `ui::math`), just without needing a Markdown wrapper.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LatexAnnotation {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub source: String,
}

/// An embedded raster image. `bytes` keeps the original encoded file (PNG,
/// JPEG, ...) exactly as read from disk or clipboard - decoding happens at
/// render time - so saving never re-encodes and the document stays
/// self-contained (same idea as `PdfSource.bytes`). `width`/`height` are the
/// display size in page points.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ImageAnnotation {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(with = "blobs")]
    pub bytes: std::sync::Arc<[u8]>,
    /// The part of the picture shown, as fractions of its full width and
    /// height: (x, y, width, height). `None`: all of it. The bytes stay
    /// whole, so a crop can be undone or widened again later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<(f64, f64, f64, f64)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum AnnotationKind {
    Text(TextAnnotation),
    Stroke(StrokeAnnotation),
    Shape(ShapeAnnotation),
    Markdown(MarkdownAnnotation),
    Latex(LatexAnnotation),
    Image(ImageAnnotation),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Annotation {
    pub id: Uuid,
    /// The layer it is on (`Layer::id`); the nil id is the first layer
    /// every document has, which is also where marks from before layers
    /// are.
    #[serde(default, skip_serializing_if = "Uuid::is_nil")]
    pub layer: Uuid,
    pub kind: AnnotationKind,
}

/// A layer of marks that runs through the whole document: it can be
/// hidden (also from export) and locked against changes. Layers are drawn
/// in the order the document lists them, the first at the bottom.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: Uuid,
    pub name: String,
    pub visible: bool,
    pub locked: bool,
}

impl Layer {
    /// The layer every document starts with.
    pub fn first() -> Layer {
        Layer { id: Uuid::nil(), name: "Layer 1".to_string(), visible: true, locked: false }
    }
}

fn default_layers() -> Vec<Layer> {
    vec![Layer::first()]
}

/// Where the layer `id` is in `layers`, from the bottom; a layer that
/// isn't there (any more) counts as the first.
pub fn layer_rank(layers: &[Layer], id: Uuid) -> usize {
    layers.iter().position(|l| l.id == id).unwrap_or(0)
}

/// The layer `id`, or the first for one that isn't there.
fn layer_of(layers: &[Layer], id: Uuid) -> Option<&Layer> {
    layers.get(layer_rank(layers, id))
}

/// Whether marks on layer `id` are drawn.
pub fn layer_visible(layers: &[Layer], id: Uuid) -> bool {
    layer_of(layers, id).is_none_or(|l| l.visible)
}

/// Whether marks on layer `id` can be picked, moved, erased or changed:
/// shown and not locked.
pub fn layer_editable(layers: &[Layer], id: Uuid) -> bool {
    layer_of(layers, id).is_none_or(|l| l.visible && !l.locked)
}

/// The annotations of a page that are drawn, bottom first, with their
/// index in `annotations`: those on visible layers, layer by layer (and in
/// their own order within one).
pub fn painted<'a>(layers: &[Layer], annotations: &'a [Annotation]) -> Vec<(usize, &'a Annotation)> {
    let mut shown: Vec<(usize, &Annotation)> =
        annotations.iter().enumerate().filter(|(_, a)| layer_visible(layers, a.layer)).collect();
    if layers.len() > 1 {
        shown.sort_by_key(|(_, a)| layer_rank(layers, a.layer));
    }
    shown
}

/// Room added around a page's background (its PDF page, or its paper as
/// first sized), in points, to write beside or below it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct Margins {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Margins {
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    /// The margins of the page turned a quarter turn.
    pub fn turned(self, clockwise: bool) -> Self {
        let Self { left, top, right, bottom } = self;
        if clockwise {
            Self { left: bottom, top: left, right: top, bottom: right }
        } else {
            Self { left: top, top: right, right: bottom, bottom: left }
        }
    }
}

/// A page in the document. Coordinates/sizes are in PDF points.
/// `width`/`height` are the whole page, margins included.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Page {
    /// Tells the page from the others wherever it is moved, also to the
    /// other devices a file is shared with (see `engine::merge`).
    #[serde(default)]
    pub id: Uuid,
    pub kind: PageKind,
    pub width: f64,
    pub height: f64,
    pub annotations: Vec<Annotation>,
    #[serde(default, skip_serializing_if = "Margins::is_zero")]
    pub margins: Margins,
}

impl Page {
    /// Brings numbers no page made here can have - in a file that is broken
    /// or was made to do harm - back to ones that can be drawn.
    pub fn repair(&mut self) {
        self.width = self.width.clamp(1.0, MAX_PAGE_SIDE);
        self.height = self.height.clamp(1.0, MAX_PAGE_SIDE);
        if let PageKind::Blank { pattern_spacing, .. } = &mut self.kind
            && *pattern_spacing < 1.0
        {
            *pattern_spacing = DEFAULT_PATTERN_SPACING;
        }
    }

    /// Where the background sits on the page: (x, y, width, height).
    pub fn background_rect(&self) -> (f64, f64, f64, f64) {
        let Margins { left, top, right, bottom } = self.margins;
        (left, top, (self.width - left - right).max(1.0), (self.height - top - bottom).max(1.0))
    }
}

/// A page as a document holds it: shared with the undo history, the saved
/// and autosaved snapshots and the caches until it is changed, and only then
/// copied. So a step to undo costs a pointer a page, not a copy of every
/// mark in the document, and pages nobody touched compare at once.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(transparent)]
pub struct SharedPage(Arc<Page>);

impl From<Page> for SharedPage {
    fn from(page: Page) -> Self {
        Self(Arc::new(page))
    }
}

impl std::ops::Deref for SharedPage {
    type Target = Page;

    fn deref(&self) -> &Page {
        &self.0
    }
}

/// Copies the page first if it is shared: only borrow a page mutably to
/// change it.
impl std::ops::DerefMut for SharedPage {
    fn deref_mut(&mut self) -> &mut Page {
        Arc::make_mut(&mut self.0)
    }
}

impl PartialEq for SharedPage {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

/// The imported PDF, embedded so a saved document stays self-contained.
/// `bytes` is `Arc`-shared with the runtime poppler handle (`PdfDocument`)
/// rather than duplicated, since both need their own owner of the same data.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PdfSource {
    pub name: String,
    #[serde(with = "blobs")]
    pub bytes: std::sync::Arc<[u8]>,
}

/// How the big byte fields (embedded PDFs, pictures) are written. Plain
/// serde writes them as a list of numbers - in JSON about 3.5 times their
/// size, slow to write and to compress. Inside `blobs::collect` each one
/// is written as its index in a list of blobs instead, to be stored raw
/// beside the JSON; inside `blobs::provide` such an index is read back
/// from that list. Lists of numbers (files from before) are always read.
pub mod blobs {
    use std::cell::RefCell;
    use std::sync::Arc;

    use serde::de::{self, SeqAccess, Visitor};
    use serde::{Deserializer, Serializer};

    thread_local! {
        static OUT: RefCell<Option<Vec<Arc<[u8]>>>> = const { RefCell::new(None) };
        static IN: RefCell<Option<Vec<Arc<[u8]>>>> = const { RefCell::new(None) };
    }

    /// Runs `write` (which serializes something) with the blobs collected
    /// instead of written inline; returns its result and the blobs, each
    /// shared one once.
    pub fn collect<T>(write: impl FnOnce() -> T) -> (T, Vec<Arc<[u8]>>) {
        OUT.with(|out| *out.borrow_mut() = Some(Vec::new()));
        let result = write();
        let blobs = OUT.with(|out| out.borrow_mut().take()).unwrap_or_default();
        (result, blobs)
    }

    /// Runs `read` (which deserializes something) with `blobs` as the list
    /// indices refer to.
    pub fn provide<T>(blobs: Vec<Arc<[u8]>>, read: impl FnOnce() -> T) -> T {
        IN.with(|list| *list.borrow_mut() = Some(blobs));
        let result = read();
        IN.with(|list| list.borrow_mut().take());
        result
    }

    pub fn serialize<S: Serializer>(bytes: &Arc<[u8]>, s: S) -> Result<S::Ok, S::Error> {
        let index = OUT.with(|out| {
            let mut out = out.borrow_mut();
            let list = out.as_mut()?;
            // A blob shared by several pages or copies is stored once.
            Some(match list.iter().position(|b| Arc::ptr_eq(b, bytes)) {
                Some(i) => i,
                None => {
                    list.push(bytes.clone());
                    list.len() - 1
                }
            })
        });
        match index {
            Some(i) => s.serialize_u64(i as u64),
            None => s.serialize_bytes(bytes),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<[u8]>, D::Error> {
        struct Blob;
        impl<'de> Visitor<'de> for Blob {
            type Value = Arc<[u8]>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list of bytes or a blob index")
            }

            fn visit_u64<E: de::Error>(self, i: u64) -> Result<Arc<[u8]>, E> {
                IN.with(|list| {
                    let list = list.borrow();
                    let blob = list.as_ref().and_then(|l| l.get(i as usize));
                    blob.cloned().ok_or_else(|| E::custom(format!("no blob #{i}")))
                })
            }

            fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Arc<[u8]>, E> {
                Ok(bytes.into())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Arc<[u8]>, A::Error> {
                let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(b) = seq.next_element::<u8>()? {
                    bytes.push(b);
                }
                Ok(bytes.into())
            }
        }
        d.deserialize_any(Blob)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Document {
    /// The PDF the document was opened from (or the first one inserted into
    /// a document that had none).
    pub source: Option<PdfSource>,
    /// PDFs inserted into the document later. Only ever non-empty when
    /// `source` is set, and never shrinks: undoing an insert leaves its
    /// source behind so page references stay valid across undo/redo.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_sources: Vec<PdfSource>,
    pub pages: Vec<SharedPage>,
    /// Never empty; the first is drawn at the bottom.
    #[serde(default = "default_layers")]
    pub layers: Vec<Layer>,
}

impl Document {
    pub fn new() -> Self {
        Self { source: None, extra_sources: Vec::new(), pages: Vec::new(), layers: default_layers() }
    }

    /// The bytes of every picture placed on the pages, in order.
    pub fn pictures(&self) -> impl Iterator<Item = &std::sync::Arc<[u8]>> {
        self.pages.iter().flat_map(|page| &page.annotations).filter_map(|a| match &a.kind {
            AnnotationKind::Image(image) => Some(&image.bytes),
            _ => None,
        })
    }

    /// Every embedded PDF, in the order `PageKind::Pdf::source` indexes them.
    pub fn sources(&self) -> impl Iterator<Item = &PdfSource> {
        self.source.iter().chain(self.extra_sources.iter())
    }

    /// Embeds `pdf` and returns the index its pages refer to it by. A PDF
    /// that is already embedded (same bytes) is reused instead of stored twice.
    pub fn add_source(&mut self, pdf: PdfSource) -> usize {
        if let Some(existing) = self.sources().position(|s| s.bytes == pdf.bytes) {
            return existing;
        }
        if self.source.is_none() {
            self.source = Some(pdf);
            0
        } else {
            self.extra_sources.push(pdf);
            self.extra_sources.len()
        }
    }

    /// Inserts one page per entry of `sizes` at `at`, showing the pages of
    /// embedded PDF `source` in order.
    pub fn insert_pdf_pages(&mut self, at: usize, source: usize, sizes: &[(f64, f64)]) {
        let at = at.min(self.pages.len());
        let pages = sizes.iter().enumerate().map(|(page_index, &(width, height))| {
            Page {
                id: Uuid::new_v4(),
                kind: PageKind::Pdf { page_index, source, turns: 0 },
                width,
                height,
                margins: Margins::default(),
                annotations: Vec::new(),
            }
            .into()
        });
        self.pages.splice(at..at, pages);
    }

    pub fn insert_blank_page(
        &mut self,
        at: usize,
        width: f64,
        height: f64,
        color: Color,
        pattern: PagePattern,
        pattern_spacing: f64,
    ) {
        let page = Page {
            id: Uuid::new_v4(),
            kind: PageKind::Blank { color, pattern, pattern_spacing },
            width,
            height,
            margins: Margins::default(),
            annotations: Vec::new(),
        };
        self.pages.insert(at.min(self.pages.len()), page.into());
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_without_a_fill_loads_and_saves_unfilled() {
        let old = r#"{"shape":"Rectangle","x0":1.0,"y0":2.0,"x1":3.0,"y1":4.0,"color":{"r":0.0,"g":0.0,"b":0.0,"a":1.0},"width":2.0}"#;
        let shape: ShapeAnnotation = serde_json::from_str(old).unwrap();
        assert_eq!(shape.fill, ShapeFill::NONE);
        assert!(!serde_json::to_string(&shape).unwrap().contains("fill"), "files stay as they were");
        let filled = ShapeAnnotation { fill: ShapeFill::LIGHT, ..shape.clone() };
        let back: ShapeAnnotation = serde_json::from_str(&serde_json::to_string(&filled).unwrap()).unwrap();
        assert_eq!(back.fill, ShapeFill::LIGHT);
        assert!(!serde_json::to_string(&shape).unwrap().contains("corners"));
    }

    #[test]
    fn a_fill_between_the_old_ones_is_kept_and_older_versions_show_the_nearest() {
        let old = r#"{"shape":"Rectangle","x0":1.0,"y0":2.0,"x1":3.0,"y1":4.0,"color":{"r":0.0,"g":0.0,"b":0.0,"a":1.0},"width":2.0,"fill":"Solid"}"#;
        let shape: ShapeAnnotation = serde_json::from_str(old).unwrap();
        assert_eq!(shape.fill, ShapeFill::SOLID);
        assert_eq!(serde_json::to_value(&shape).unwrap(), serde_json::from_str::<serde_json::Value>(old).unwrap());
        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        for (opacity, color, name) in [(0.01, None, "Light"), (0.35, Some(red), "Light"), (0.75, Some(red), "Solid")] {
            let filled = ShapeAnnotation { fill: ShapeFill { opacity, color }, ..shape.clone() };
            let json = serde_json::to_value(&filled).unwrap();
            assert_eq!(json["fill"], name);
            assert_eq!(serde_json::from_value::<ShapeAnnotation>(json).unwrap(), filled);
        }
    }

    #[test]
    fn a_polygon_keeps_its_corners() {
        let old = r#"{"shape":"Rectangle","x0":1.0,"y0":2.0,"x1":3.0,"y1":4.0,"color":{"r":0.0,"g":0.0,"b":0.0,"a":1.0},"width":2.0}"#;
        let shape: ShapeAnnotation = serde_json::from_str(old).unwrap();
        let triangle =
            ShapeAnnotation { shape: ShapeKind::Polygon, corners: vec![(1.0, 2.0), (3.0, 4.0), (5.0, 6.0)], ..shape };
        let back: ShapeAnnotation = serde_json::from_str(&serde_json::to_string(&triangle).unwrap()).unwrap();
        assert_eq!(back, triangle);
    }

    #[test]
    fn shared_parts_compare_equal_at_once_and_copies_by_content() {
        let points: Arc<[(f64, f64)]> = Arc::from([(1.0, 2.0), (3.0, 4.0)]);
        let stroke = |points: Arc<[(f64, f64)]>| StrokeAnnotation {
            points,
            color: Color::BLACK,
            width: 2.0,
            pressures: Arc::default(),
            dash: LineStyle::Solid,
            dash_start: 0.0,
        };
        let a = stroke(points.clone());
        assert_eq!(a, stroke(points));
        assert_eq!(a, stroke(Arc::from([(1.0, 2.0), (3.0, 4.0)])));
        assert_ne!(a, stroke(Arc::from([(1.0, 2.0), (3.0, 5.0)])));
        assert_ne!(a, StrokeAnnotation { width: 3.0, ..a.clone() });
        let pdf = |bytes: &[u8]| PdfSource { name: "a.pdf".into(), bytes: bytes.into() };
        assert_eq!(pdf(b"%PDF-1"), pdf(b"%PDF-1"));
        assert_ne!(pdf(b"%PDF-1"), pdf(b"%PDF-2"));
    }

    #[test]
    fn insert_blank_page_adds_page_at_index() {
        let mut doc = Document::new();
        doc.insert_blank_page(0, 595.0, 842.0, Color::WHITE, PagePattern::Plain, DEFAULT_PATTERN_SPACING);
        doc.insert_blank_page(1, 200.0, 300.0, Color::WHITE, PagePattern::Plain, DEFAULT_PATTERN_SPACING);

        assert_eq!(doc.pages.len(), 2);
        assert_eq!(doc.pages[1].width, 200.0);
        assert!(matches!(doc.pages[1].kind, PageKind::Blank { .. }));
        // Out-of-range index is clamped to the end.
        doc.insert_blank_page(999, 100.0, 100.0, Color::WHITE, PagePattern::Plain, DEFAULT_PATTERN_SPACING);
        assert_eq!(doc.pages.len(), 3);
        assert_eq!(doc.pages[2].width, 100.0);
    }

    #[test]
    fn a_page_is_shared_until_it_is_changed() {
        let mut doc = Document::new();
        doc.insert_blank_page(0, 100.0, 100.0, Color::WHITE, PagePattern::Plain, 20.0);
        doc.insert_blank_page(1, 100.0, 100.0, Color::WHITE, PagePattern::Plain, 20.0);
        let before = doc.pages.clone();
        assert!(Arc::ptr_eq(&before[0].0, &doc.pages[0].0));
        doc.pages[0].width = 200.0;
        assert_eq!((before[0].width, doc.pages[0].width), (100.0, 200.0), "the snapshot stays as it was");
        assert!(before[0] != doc.pages[0]);
        assert!(Arc::ptr_eq(&before[1].0, &doc.pages[1].0), "a page nobody changed is still shared");
        // Saved as the plain page it is.
        assert_eq!(serde_json::to_string(&before[0]).unwrap(), serde_json::to_string(&*before[0]).unwrap());
    }

    fn pdf(name: &str, bytes: &[u8]) -> PdfSource {
        PdfSource { name: name.into(), bytes: bytes.to_vec().into() }
    }

    #[test]
    fn add_source_numbers_primary_then_extras_and_reuses_duplicates() {
        let mut doc = Document::new();
        assert_eq!(doc.add_source(pdf("a.pdf", b"aaa")), 0);
        assert_eq!(doc.add_source(pdf("b.pdf", b"bbb")), 1);
        assert_eq!(doc.add_source(pdf("c.pdf", b"ccc")), 2);
        // Same bytes under another name: no second copy.
        assert_eq!(doc.add_source(pdf("again.pdf", b"bbb")), 1);
        let names: Vec<&str> = doc.sources().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a.pdf", "b.pdf", "c.pdf"]);
    }

    #[test]
    fn insert_pdf_pages_splices_in_order() {
        let mut doc = Document::new();
        doc.insert_blank_page(0, 10.0, 10.0, Color::WHITE, PagePattern::Plain, DEFAULT_PATTERN_SPACING);
        doc.insert_blank_page(1, 20.0, 20.0, Color::WHITE, PagePattern::Plain, DEFAULT_PATTERN_SPACING);
        doc.insert_pdf_pages(1, 2, &[(100.0, 200.0), (300.0, 400.0)]);

        let widths: Vec<f64> = doc.pages.iter().map(|p| p.width).collect();
        assert_eq!(widths, [10.0, 100.0, 300.0, 20.0]);
        assert_eq!(doc.pages[1].kind, PageKind::Pdf { page_index: 0, source: 2, turns: 0 });
        assert_eq!(doc.pages[2].kind, PageKind::Pdf { page_index: 1, source: 2, turns: 0 });
    }

    #[test]
    fn documents_without_inserted_pdfs_keep_the_old_file_shape() {
        // No `source` on the page, no `extra_sources` on the document: files
        // stay readable by versions from before PDFs could be inserted.
        let mut doc = Document::new();
        doc.add_source(pdf("a.pdf", b"aaa"));
        doc.insert_pdf_pages(0, 0, &[(100.0, 200.0)]);
        let json = serde_json::to_string(&doc).unwrap();
        assert!(!json.contains("extra_sources"), "{json}");
        assert!(!json.contains("\"source\":0"), "{json}");

        // ...and such an old file (no new fields at all) still loads.
        let old = r#"{"source":null,"pages":[{"kind":{"Pdf":{"page_index":3}},"width":1.0,"height":2.0,"annotations":[]}]}"#;
        let loaded: Document = serde_json::from_str(old).unwrap();
        assert_eq!(loaded.pages[0].kind, PageKind::Pdf { page_index: 3, source: 0, turns: 0 });
        assert!(loaded.extra_sources.is_empty());
        assert!(loaded.pages[0].margins.is_zero());
    }

    #[test]
    fn margins_turn_with_the_page_and_are_left_out_when_none() {
        let m = Margins { left: 1.0, top: 2.0, right: 3.0, bottom: 4.0 };
        // Turned clockwise, the bottom margin ends up on the left.
        assert_eq!(m.turned(true), Margins { left: 4.0, top: 1.0, right: 2.0, bottom: 3.0 });
        assert_eq!(m.turned(true).turned(false), m);
        let mut doc = Document::new();
        doc.insert_blank_page(0, 100.0, 100.0, Color::WHITE, PagePattern::Plain, 20.0);
        assert!(!serde_json::to_string(&doc).unwrap().contains("margins"));
    }
}

