use std::cell::RefCell;
use std::io::{BufReader, BufWriter};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use gtk::cairo;

use crate::engine::pdf_worker::{RENDER_WORKER_ARG, worker_exe_path};
pub use crate::engine::worker_protocol::OutlineEntry;
use crate::engine::worker_protocol::{RenderRequest, RenderResponse, read_message, write_message};

/// The text of one PDF page: each character with its box `(x1, y1, x2,
/// y2)` in page points from the top-left corner, in reading order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageText {
    pub chars: Vec<(char, (f64, f64, f64, f64))>,
}

impl PageText {
    /// Pairs poppler's text with its per-character boxes; characters past
    /// the end of the boxes (there shouldn't be any) are dropped.
    pub fn from_layout(text: &str, boxes: &[(f32, f32, f32, f32)]) -> Self {
        let chars = text
            .chars()
            .zip(boxes.iter())
            .map(|(ch, &(x1, y1, x2, y2))| (ch, (x1 as f64, y1 as f64, x2 as f64, y2 as f64)))
            .collect();
        Self { chars }
    }

    pub fn text(&self) -> String {
        self.chars.iter().map(|(ch, _)| *ch).collect()
    }
}

/// One sandboxed render worker with one PDF loaded (see
/// `engine::pdf_worker::run_render_worker`): a malicious/malformed PDF
/// exploiting a bug in poppler's C++ parser can't do anything with the
/// app's own privileges - the worker never gets filesystem write/execute
/// access at all. Spawned on `spawn`, killed on `Drop`.
struct Worker {
    child: Child,
    io: RefCell<(BufWriter<ChildStdin>, BufReader<ChildStdout>)>,
    page_sizes: Vec<(f64, f64)>,
}

/// The renderers for a document's embedded PDFs, in `Document::sources`
/// order: one worker process per PDF, so a `source` index here is the same
/// one `PageKind::Pdf::source` uses.
pub struct PdfDocument {
    sources: Vec<Worker>,
}

impl PdfDocument {
    /// Takes `Arc<[u8]>` (not `Vec<u8>`) so the caller can share the same
    /// buffer with `PdfSource.bytes` instead of duplicating it.
    pub fn from_bytes(data: Arc<[u8]>) -> Result<Self> {
        Ok(Self { sources: vec![Worker::spawn(data)?] })
    }

    /// One renderer per PDF, in the order given; `None` for no PDFs at all.
    pub fn from_sources(data: impl IntoIterator<Item = Arc<[u8]>>) -> Result<Option<Self>> {
        let sources = data.into_iter().map(Worker::spawn).collect::<Result<Vec<_>>>()?;
        Ok((!sources.is_empty()).then_some(Self { sources }))
    }

    /// Loads another PDF and returns the source index it renders under.
    pub fn add_source(&mut self, data: Arc<[u8]>) -> Result<usize> {
        self.sources.push(Worker::spawn(data)?);
        Ok(self.sources.len() - 1)
    }

    pub fn n_sources(&self) -> usize {
        self.sources.len()
    }

    /// Page count of the first PDF.
    pub fn n_pages(&self) -> usize {
        self.source_page_sizes(0).len()
    }

    /// Size of page `index` of the first PDF. Falls back to A4 for an
    /// out-of-range index rather than panicking.
    pub fn page_size(&self, index: usize) -> (f64, f64) {
        page_size_or_a4(self.source_page_sizes(0), index)
    }

    /// The page sizes of PDF `source` (empty for an unknown source).
    pub fn source_page_sizes(&self, source: usize) -> &[(f64, f64)] {
        self.sources.get(source).map(|w| w.page_sizes.as_slice()).unwrap_or(&[])
    }

    /// The text of page `index` of PDF `source`.
    pub fn page_text(&self, source: usize, index: usize) -> Result<PageText> {
        let worker = self.sources.get(source).ok_or_else(|| anyhow::anyhow!("no embedded PDF #{source}"))?;
        worker.page_text(index)
    }

    /// The table of contents of PDF `source` (empty if it has none).
    pub fn outline(&self, source: usize) -> Result<Vec<OutlineEntry>> {
        let worker = self.sources.get(source).ok_or_else(|| anyhow::anyhow!("no embedded PDF #{source}"))?;
        worker.outline()
    }

    /// Renders page `index` of PDF `source` at `width x height` device
    /// pixels (the caller controls resolution via `zoom`) and returns it
    /// ready to blit via `Context::set_source_surface`.
    pub fn render_page_argb(
        &self,
        source: usize,
        index: usize,
        width: i32,
        height: i32,
        zoom: f64,
    ) -> Result<cairo::ImageSurface> {
        let worker = self.sources.get(source).ok_or_else(|| anyhow::anyhow!("no embedded PDF #{source}"))?;
        worker.render_page_argb(index, width, height, zoom)
    }
}

impl Worker {
    fn spawn(data: Arc<[u8]>) -> Result<Self> {
        let mut child = Command::new(worker_exe_path())
            .arg(RENDER_WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("spawning sandboxed PDF render worker")?;
        let mut stdin = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));

        write_message(&mut stdin, &RenderRequest::Load, &data)?;
        let (resp, _): (RenderResponse, Vec<u8>) = read_message(&mut stdout)?;
        let page_sizes = match resp {
            RenderResponse::Loaded { page_sizes } => page_sizes,
            RenderResponse::Error(msg) => bail!("could not open PDF: {msg}"),
            _ => bail!("unexpected worker response to Load"),
        };

        Ok(Self { child, io: RefCell::new((stdin, stdout)), page_sizes })
    }

    fn page_text(&self, index: usize) -> Result<PageText> {
        let mut io = self.io.borrow_mut();
        let (stdin, stdout) = &mut *io;
        write_message(stdin, &RenderRequest::PageText { page_index: index }, &[])?;
        let (resp, _): (RenderResponse, Vec<u8>) = read_message(stdout)?;
        match resp {
            RenderResponse::Text { text, boxes } => Ok(PageText::from_layout(&text, &boxes)),
            RenderResponse::Error(msg) => bail!("reading page text failed: {msg}"),
            _ => bail!("unexpected worker response to PageText"),
        }
    }

    fn outline(&self) -> Result<Vec<OutlineEntry>> {
        let mut io = self.io.borrow_mut();
        let (stdin, stdout) = &mut *io;
        write_message(stdin, &RenderRequest::Outline, &[])?;
        let (resp, _): (RenderResponse, Vec<u8>) = read_message(stdout)?;
        match resp {
            RenderResponse::Outline { entries } => Ok(entries),
            RenderResponse::Error(msg) => bail!("reading the table of contents failed: {msg}"),
            _ => bail!("unexpected worker response to Outline"),
        }
    }

    fn render_page_argb(&self, index: usize, width: i32, height: i32, zoom: f64) -> Result<cairo::ImageSurface> {
        let mut io = self.io.borrow_mut();
        let (stdin, stdout) = &mut *io;
        write_message(stdin, &RenderRequest::RenderPage { page_index: index, width, height, zoom }, &[])?;
        let (resp, data): (RenderResponse, Vec<u8>) = read_message(stdout)?;
        match resp {
            RenderResponse::Rendered { width, height, stride } => {
                cairo::ImageSurface::create_for_data(data, cairo::Format::ARgb32, width, height, stride)
                    .map_err(|e| anyhow::anyhow!("building surface from worker output: {e}"))
            }
            RenderResponse::Error(msg) => bail!("render failed: {msg}"),
            _ => bail!("unexpected worker response to RenderPage"),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn page_size_or_a4(sizes: &[(f64, f64)], index: usize) -> (f64, f64) {
    sizes.get(index).copied().unwrap_or((595.0, 842.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_page_with_content() {
        let Ok(path) = std::env::var("INKPDF_TEST_PDF") else {
            eprintln!("INKPDF_TEST_PDF not set - skipping");
            return;
        };

        let data = std::fs::read(&path).expect("read pdf");
        let pdf = PdfDocument::from_bytes(data.into()).expect("PDF should load");
        assert!(pdf.n_pages() > 0);

        let (w, h) = pdf.page_size(0);
        let mut surface = pdf.render_page_argb(0, 0, w.ceil() as i32, h.ceil() as i32, 1.0).expect("render should succeed");
        surface.flush();

        let data = surface.data().expect("surface data readable");
        let non_white = data.iter().filter(|&&b| b != 0xFF).count();
        assert!(non_white > 0, "rendered page is blank");
    }

    /// A one-page PDF with `text` written at (72, 100), made with cairo.
    fn pdf_with_text(text: &str) -> Vec<u8> {
        let path = std::env::temp_dir().join(format!("inkpdf-text-test-{}.pdf", uuid::Uuid::new_v4()));
        {
            let surface = cairo::PdfSurface::new(595.0, 842.0, &path).unwrap();
            let c = cairo::Context::new(&surface).unwrap();
            c.set_font_size(24.0);
            c.move_to(72.0, 100.0);
            c.show_text(text).unwrap();
            surface.finish();
        }
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();
        bytes
    }

    #[test]
    fn page_text_comes_with_a_box_per_character() {
        let pdf = PdfDocument::from_bytes(pdf_with_text("Hello PDF").into()).expect("PDF should load");
        let text = pdf.page_text(0, 0).expect("page text");
        assert!(text.text().contains("Hello PDF"), "got {:?}", text.text());
        let (ch, (x1, y1, x2, y2)) = text.chars[0];
        assert_eq!(ch, 'H');
        assert!(x2 > x1 && y2 > y1, "boxes have a size");
        // Written at x 72 on a baseline at y 100, measured from the top.
        assert!((70.0..80.0).contains(&x1), "x1 {x1}");
        assert!(y1 < 100.0 && y2 > 90.0, "y counts from the top: {y1}..{y2}");
    }

    /// A three-page PDF (200 pt tall pages) whose outline is "Intro" ->
    /// page 1, "Part" -> page 2, 50 pt from its top, and, under it, "Detail" -> page 3 through the named
    /// destination "detail".
    fn pdf_with_outline() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R /Dests << /detail [5 0 R /Fit] >> >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
            "<< /Type /Outlines /First 7 0 R /Last 8 0 R /Count 3 >>",
            "<< /Title (Intro) /Parent 6 0 R /Next 8 0 R /Dest [3 0 R /Fit] >>",
            "<< /Title (Part) /Parent 6 0 R /Prev 7 0 R /First 9 0 R /Last 9 0 R /Count 1 /Dest [4 0 R /XYZ 0 150 0] >>",
            "<< /Title (Detail) /Parent 8 0 R /Dest /detail >>",
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
        }
        let xref = pdf.len();
        pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for offset in offsets {
            pdf.extend(format!("{offset:010} 00000 n \n").bytes());
        }
        pdf.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        pdf
    }

    #[test]
    fn the_outline_comes_with_depths_and_pages() {
        let pdf = PdfDocument::from_bytes(pdf_with_outline().into()).expect("PDF should load");
        let entry = |depth, title: &str, page, top| OutlineEntry { depth, title: title.into(), page: Some(page), top };
        assert_eq!(
            pdf.outline(0).unwrap(),
            vec![entry(0, "Intro", 0, None), entry(0, "Part", 1, Some(50.0)), entry(1, "Detail", 2, None)]
        );
    }

    #[test]
    fn a_pdf_without_an_outline_has_an_empty_one() {
        let pdf = PdfDocument::from_bytes(pdf_with_text("No outline").into()).expect("PDF should load");
        assert!(pdf.outline(0).unwrap().is_empty());
    }

    #[test]
    fn page_size_falls_back_instead_of_panicking_on_out_of_range_index() {
        assert_eq!(page_size_or_a4(&[(100.0, 200.0)], 5), (595.0, 842.0));
        assert_eq!(page_size_or_a4(&[(100.0, 200.0)], 0), (100.0, 200.0));
    }
}
