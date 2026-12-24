//! Subprocess entry points for all poppler/cairo interaction with untrusted
//! PDF bytes - both are re-invocations of the same `inkpdf` binary (see
//! `main.rs`'s argv dispatch), sandboxed via `engine::sandbox::apply` before
//! touching a single byte of PDF content:
//!
//! - **render worker**: long-lived, one per open PDF tab. Loads the PDF
//!   once, then serves repeated raster-render requests for on-screen
//!   display (`engine::pdf::PdfDocument` is the client side of this).
//! - **export worker**: short-lived, one per "Export as PDF" click. Given a
//!   whole (already-flattened) `Document` model, writes the real PDF file
//!   to a destination path fixed at spawn time, then exits.
//!
//! Splitting these two roles - rather than one do-everything worker - keeps
//! each one's sandbox tight: neither gets any filesystem write access. The
//! export worker opens the one file it writes before the sandbox closes in,
//! and writes through that.

use std::io::{stdin, stdout};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use gtk::cairo;
use gtk::glib;

use crate::engine::document::Document;
use crate::engine::{ipc, sandbox};
use crate::engine::worker_protocol::{
    ExportRequest, ExportResponse, OutlineEntry, RenderRequest, RenderResponse, read_message, write_message,
};

pub const RENDER_WORKER_ARG: &str = "--pdf-render-worker";
pub const EXPORT_WORKER_ARG: &str = "--pdf-export-worker";
/// Not a real worker role - just proves the sandbox blocks what it should;
/// see `sandbox::run_selftest`.
pub const SANDBOX_SELFTEST_ARG: &str = "--pdf-sandbox-selftest";

/// Path to the `inkpdf` binary to re-invoke as a worker. Uses the real
/// running executable in production; unit tests run inside a separate test
/// harness binary that has no worker-dispatch logic of its own -
/// `CARGO_BIN_EXE_inkpdf` isn't available here (Cargo only sets it for
/// integration tests/benches), so tests look for the `inkpdf` binary that
/// `cargo test` already built alongside the harness. Where the harness sits
/// relative to it depends on the Cargo version (`target/<profile>/deps/`, or
/// `target/<profile>/build/inkpdf/<hash>/out/` with the newer build-dir
/// layout), so this walks up to the first directory that has one.
#[cfg(not(test))]
pub(crate) fn worker_exe_path() -> PathBuf {
    std::env::current_exe().expect("current executable path")
}

#[cfg(test)]
pub(crate) fn worker_exe_path() -> PathBuf {
    let harness = std::env::current_exe().expect("current test exe path");
    harness
        .ancestors()
        .skip(1) // the harness binary itself
        .map(|dir| dir.join(format!("inkpdf{}", std::env::consts::EXE_SUFFIX)))
        .find(|candidate| candidate.is_file())
        .expect("inkpdf binary built next to the test harness")
}

/// Spawns a fresh, sandboxed export worker, hands it `doc`, and waits for it
/// to write the flattened PDF to `path`.
pub fn spawn_export_worker(doc: &Document, path: &Path) -> Result<()> {
    let mut child = Command::new(worker_exe_path())
        .arg(EXPORT_WORKER_ARG)
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("spawning sandboxed PDF export worker")?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");

    // As in a saved file: the PDFs and pictures raw, not as JSON numbers.
    let packed = crate::engine::storage::to_bytes(doc).context("serializing document for export")?;
    write_message(&mut stdin, &ExportRequest::Export, &packed)?;
    drop(packed);

    let result = loop {
        match read_message(&mut stdout)?.0 {
            ExportResponse::Picture(index) => {
                let surface = doc.pictures().nth(index).and_then(|bytes| crate::ui::canvas::decode_picture(bytes, 1));
                let size = surface.as_ref().map(|s| (s.width(), s.height()));
                match surface {
                    Some(mut surface) => {
                        let pixels = surface.data().context("reading a decoded picture")?;
                        write_message(&mut stdin, &ExportRequest::Picture(size), &pixels)?;
                    }
                    None => write_message(&mut stdin, &ExportRequest::Picture(None), &[])?,
                }
            }
            ExportResponse::Done => break Ok(()),
            ExportResponse::Error(msg) => break Err(anyhow::anyhow!("{msg}")),
        }
    };
    drop(stdin);
    child.wait().ok();
    result
}

/// Entry point when re-invoked with [`RENDER_WORKER_ARG`]. Never returns
/// normally - exits once the parent closes its end of the pipe (the tab
/// closed, or the app quit).
pub fn run_render_worker() -> ! {
    let unprotected = sandbox::apply().err();

    let mut stdin = stdin().lock();
    // Rust's stdout writes out at every newline - in a page's pixels, every
    // 0x0A byte. Buffered, a reply goes out in a few big writes.
    let mut stdout = std::io::BufWriter::with_capacity(1 << 16, stdout().lock());
    let mut doc: Option<poppler::Document> = None;
    let mut has_type3 = None;

    loop {
        let Ok((req, blob)) = read_message::<RenderRequest, _>(&mut stdin) else {
            std::process::exit(0);
        };
        match req {
            RenderRequest::Load => {
                let bytes = glib::Bytes::from_owned(blob);
                let resp = match poppler::Document::from_bytes(&bytes, None) {
                    Ok(d) => {
                        let n = d.n_pages().max(0) as usize;
                        let page_sizes =
                            (0..n).map(|i| d.page(i as i32).map(|p| p.size()).unwrap_or((595.0, 842.0))).collect();
                        doc = Some(d);
                        has_type3 = None;
                        RenderResponse::Loaded { page_sizes, unprotected: unprotected.clone() }
                    }
                    Err(e) => RenderResponse::Error(format!("could not open PDF: {e}")),
                };
                let _ = write_message(&mut stdout, &resp, &[]);
            }
            RenderRequest::PageText { page_index } => {
                let resp = match page_text(doc.as_ref(), page_index) {
                    Ok((text, boxes)) => RenderResponse::Text { text, boxes },
                    Err(e) => RenderResponse::Error(format!("{e:#}")),
                };
                let _ = write_message(&mut stdout, &resp, &[]);
            }
            RenderRequest::Outline => {
                let resp = match doc.as_ref() {
                    Some(doc) => RenderResponse::Outline { entries: outline(doc) },
                    None => RenderResponse::Error("no PDF loaded".into()),
                };
                let _ = write_message(&mut stdout, &resp, &[]);
            }
            RenderRequest::RenderPage { page_index, width, height, zoom } => {
                let began = std::time::Instant::now();
                let mut times = type3_times(zoom);
                if times > 1 && !*has_type3.get_or_insert_with(|| doc.as_ref().is_some_and(has_type3_fonts)) {
                    times = 1;
                }
                let millis = || began.elapsed().as_secs_f64() * 1000.0;
                // Into shared memory handed over whole, if it can be made;
                // else through the stream. Either way word of the memory
                // comes first.
                if let Ok((memory, stride)) = render_to_memory(doc.as_ref(), page_index, width, height, zoom, times) {
                    let millis = millis();
                    if ipc::send_memory(&mut stdout, Some(memory)).is_err() {
                        std::process::exit(0);
                    }
                    let _ = write_message(&mut stdout, &RenderResponse::Rendered { width, height, stride, millis }, &[]);
                    continue;
                }
                if ipc::send_memory(&mut stdout, None).is_err() {
                    std::process::exit(0);
                }
                match render_one_page(doc.as_ref(), page_index, width, height, zoom, times) {
                    Ok(mut surface) => {
                        let header = RenderResponse::Rendered {
                            width: surface.width(),
                            height: surface.height(),
                            stride: surface.stride(),
                            millis: millis(),
                        };
                        // Sent straight from the surface, not copied first.
                        match surface.data() {
                            Ok(data) => {
                                let _ = write_message(&mut stdout, &header, &data);
                            }
                            Err(e) => {
                                let _ = write_message(&mut stdout, &RenderResponse::Error(format!("{e}")), &[]);
                            }
                        }
                    }
                    Err(e) => {
                        let _ = write_message(&mut stdout, &RenderResponse::Error(format!("{e:#}")), &[]);
                    }
                }
            }
        }
    }
}

/// Entries past these are left out of a table of contents: a hostile PDF
/// could otherwise nest or repeat entries without end.
const OUTLINE_MAX_ENTRIES: usize = 5000;
const OUTLINE_MAX_DEPTH: usize = 16;

/// The PDF's table of contents, depth first. poppler-rs doesn't wrap an
/// entry's action, so this walks the outline through the C API.
fn outline(doc: &poppler::Document) -> Vec<OutlineEntry> {
    use gtk::glib::translate::ToGlibPtr;
    use poppler::ffi;

    /// The page (from 0) `dest` leads to and, if it says, where on it
    /// (points from the top), looking up a named destination.
    unsafe fn dest_target(doc: &poppler::Document, dest: *const ffi::PopplerDest) -> Option<(usize, Option<f64>)> {
        // SAFETY (caller): `doc` is live and `dest` null or poppler's own.
        unsafe {
            if dest.is_null() {
                return None;
            }
            if (*dest).type_ == ffi::POPPLER_DEST_NAMED {
                let named = ffi::poppler_document_find_dest(doc.to_glib_none().0, (*dest).named_dest);
                if named.is_null() {
                    return None;
                }
                let target = dest_target(doc, named);
                ffi::poppler_dest_free(named);
                return target;
            }
            let page = usize::try_from((*dest).page_num).ok()?.checked_sub(1)?;
            // These kinds name a top edge, in PDF points from the bottom.
            let has_top = matches!((*dest).type_, ffi::POPPLER_DEST_XYZ | ffi::POPPLER_DEST_FITH | ffi::POPPLER_DEST_FITBH | ffi::POPPLER_DEST_FITR);
            let height = doc.page(page as i32).map(|p| p.size().1);
            let top = height.filter(|_| has_top).map(|h| (h - (*dest).top).clamp(0.0, h));
            Some((page, top))
        }
    }

    unsafe fn walk(doc: &poppler::Document, iter: *mut ffi::PopplerIndexIter, depth: usize, out: &mut Vec<OutlineEntry>) {
        // SAFETY (caller): `doc` and `iter` are live; every action and
        // child iterator poppler hands out here is freed here.
        unsafe {
            loop {
                if out.len() >= OUTLINE_MAX_ENTRIES {
                    return;
                }
                let action = ffi::poppler_index_iter_get_action(iter);
                if !action.is_null() {
                    let title = (*action).any.title;
                    let title = if title.is_null() {
                        String::new()
                    } else {
                        std::ffi::CStr::from_ptr(title).to_string_lossy().trim().to_string()
                    };
                    let target = if (*action).type_ == ffi::POPPLER_ACTION_GOTO_DEST {
                        dest_target(doc, (*action).goto_dest.dest)
                    } else {
                        None
                    };
                    let (page, top) = target.map_or((None, None), |(page, top)| (Some(page), top));
                    out.push(OutlineEntry { depth, title, page, top });
                    ffi::poppler_action_free(action);
                }
                if depth + 1 < OUTLINE_MAX_DEPTH {
                    let child = ffi::poppler_index_iter_get_child(iter);
                    if !child.is_null() {
                        walk(doc, child, depth + 1, out);
                        ffi::poppler_index_iter_free(child);
                    }
                }
                if ffi::poppler_index_iter_next(iter) == 0 {
                    return;
                }
            }
        }
    }

    let mut out = Vec::new();
    // SAFETY: `doc` outlives the walk; the root iterator (null when the PDF
    // has no outline) is freed after it.
    unsafe {
        let iter = ffi::poppler_index_iter_new(doc.to_glib_none().0);
        if !iter.is_null() {
            walk(doc, iter, 0, &mut out);
            ffi::poppler_index_iter_free(iter);
        }
    }
    out
}

/// A character's box: (x1, y1, x2, y2).
type CharBox = (f32, f32, f32, f32);

/// The text of page `page_index` and one box per character of it, as
/// poppler lays them out (top-left origin, page points). The text layout
/// call isn't wrapped by poppler-rs, so it goes through the C API.
fn page_text(doc: Option<&poppler::Document>, page_index: usize) -> Result<(String, Vec<CharBox>)> {
    use gtk::glib::translate::ToGlibPtr;
    let doc = doc.ok_or_else(|| anyhow::anyhow!("no PDF loaded"))?;
    let page = doc.page(page_index as i32).ok_or_else(|| anyhow::anyhow!("page index out of range"))?;
    let text = page.text().map(|t| t.to_string()).unwrap_or_default();
    let mut rects: *mut poppler::ffi::PopplerRectangle = std::ptr::null_mut();
    let mut count: std::ffi::c_uint = 0;
    // SAFETY: `page` is a live PopplerPage; poppler allocates `count`
    // rectangles into `rects` (or leaves it null), which we copy out and
    // free with g_free as the API requires.
    let boxes = unsafe {
        let ok = poppler::ffi::poppler_page_get_text_layout(page.to_glib_none().0, &mut rects, &mut count);
        let boxes = if ok != 0 && !rects.is_null() {
            std::slice::from_raw_parts(rects, count as usize)
                .iter()
                .map(|r| (r.x1 as f32, r.y1 as f32, r.x2 as f32, r.y2 as f32))
                .collect()
        } else {
            Vec::new()
        };
        if !rects.is_null() {
            gtk::glib::ffi::g_free(rects.cast());
        }
        boxes
    };
    Ok((text, boxes))
}

fn render_one_page(
    doc: Option<&poppler::Document>,
    page_index: usize,
    width: i32,
    height: i32,
    zoom: f64,
    times: i32,
) -> Result<cairo::ImageSurface> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)?;
    paint_page(doc, page_index, &surface, zoom, times)?;
    Ok(surface)
}

/// How many times as big a page with Type 3 fonts is drawn at `zoom`, to
/// be shrunk then: big enough for its letters to come out (nearly) whole.
fn type3_times(zoom: f64) -> i32 {
    if zoom < 2.5 { (4.0 / zoom.max(1.0)).ceil() as i32 } else { 1 }
}

/// It isn't drawn bigger than this many pixels, though.
const TYPE3_MAX_PIXELS: i64 = 32_000_000;

/// Whether `doc` has Type 3 fonts, as PDFs printed from Chrome do. cairo
/// draws their letters as pictures cut to whole pixels, so that small ones
/// lose a stroke at the edge (an L its foot, an E too: it reads F). Looks
/// at the first pages only, for a long document's sake.
fn has_type3_fonts(doc: &poppler::Document) -> bool {
    const PAGES: i32 = 100;
    let info = poppler::FontInfo::new(doc);
    let Some(mut font) = info.scan(PAGES) else {
        return false;
    };
    loop {
        if font.font_type() == poppler::FontType::Type3 {
            return true;
        }
        if !font.next() {
            return false;
        }
    }
}

/// Paints page `page_index` of `doc` onto `surface` at `zoom`, on white;
/// drawn `times` as big and shrunk (see `has_type3_fonts`).
fn paint_page(
    doc: Option<&poppler::Document>,
    page_index: usize,
    surface: &cairo::ImageSurface,
    zoom: f64,
    times: i32,
) -> Result<()> {
    let (width, height) = (surface.width(), surface.height());
    if times > 1 {
        if i64::from(width) * i64::from(height) * i64::from(times * times) > TYPE3_MAX_PIXELS {
            return paint_page(doc, page_index, surface, zoom, times - 1);
        }
        let big = cairo::ImageSurface::create(cairo::Format::ARgb32, width * times, height * times)?;
        paint_page(doc, page_index, &big, zoom * f64::from(times), 1)?;
        {
            let c = cairo::Context::new(surface)?;
            c.scale(1.0 / f64::from(times), 1.0 / f64::from(times));
            c.set_source_surface(&big, 0.0, 0.0)?;
            c.source().set_filter(cairo::Filter::Good);
            c.set_operator(cairo::Operator::Source);
            c.paint()?;
        }
        surface.flush();
        return Ok(());
    }
    let doc = doc.ok_or_else(|| anyhow::anyhow!("no PDF loaded"))?;
    let page = doc.page(page_index as i32).ok_or_else(|| anyhow::anyhow!("page index out of range"))?;
    {
        let c = cairo::Context::new(surface)?;
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.paint()?;
        c.scale(zoom, zoom);
        page.render(&c);
    }
    surface.flush();
    Ok(())
}

/// Renders the page into fresh shared memory, so the pixels reach the main
/// process without being copied (see `engine::ipc`); returned with its
/// stride.
fn render_to_memory(
    doc: Option<&poppler::Document>,
    page_index: usize,
    width: i32,
    height: i32,
    zoom: f64,
    times: i32,
) -> Result<(ipc::SharedMemory, i32)> {
    let stride = cairo::Format::ARgb32.stride_for_width(width.max(0) as u32)?;
    let memory = ipc::paint_into_memory(width, height, stride, |surface| {
        paint_page(doc, page_index, surface, zoom, times)
    })?;
    Ok((memory, stride))
}

/// Entry point when re-invoked with [`EXPORT_WORKER_ARG`]. Opens `dest`,
/// then sandboxes itself - no write access anywhere, the open file aside -
/// reads the document, does the job (asking the app for the pictures in
/// it, decoded), replies, and exits.
pub fn run_export_worker(dest: PathBuf) -> ! {
    let file = std::fs::File::create(&dest).with_context(|| format!("could not write {}", dest.display()));
    if let Err(missing) = sandbox::apply() {
        eprintln!("[pdf worker] exporting without the full sandbox: {missing}");
    }

    let result: Result<()> = (|| {
        let file = file?;
        let (_req, blob): (ExportRequest, Vec<u8>) = read_message(&mut stdin())?;
        let doc: Document = crate::engine::storage::from_bytes(&blob).context("parsing document to export")?;
        let pictures: Vec<std::sync::Arc<[u8]>> = doc.pictures().cloned().collect();
        crate::ui::canvas::decode_pictures_with(move |bytes| {
            let index = pictures.iter().position(|picture| std::sync::Arc::ptr_eq(picture, bytes))?;
            ask_for_picture(index).inspect_err(|err| eprintln!("no picture for the export: {err:#}")).ok()?
        });
        // Reaches into `ui::canvas` for the actual drawing code (annotation
        // rendering, page patterns, math/markdown layout) rather than
        // duplicating ~thousands of lines of pure-Cairo logic that happens
        // to live there; it's `pub(crate)`-scoped and doesn't touch GTK
        // widgets, only `cairo::Context` and the document model.
        crate::ui::canvas::render_document_to_pdf(&doc, file)
    })();

    let resp = match result {
        Ok(()) => ExportResponse::Done,
        Err(e) => ExportResponse::Error(format!("{e:#}")),
    };
    let _ = write_message(&mut stdout(), &resp, &[]);
    std::process::exit(0);
}

/// In the export worker: has the app decode picture `index` of the document.
fn ask_for_picture(index: usize) -> Result<Option<cairo::ImageSurface>> {
    write_message(&mut stdout(), &ExportResponse::Picture(index), &[])?;
    let (ExportRequest::Picture(size), pixels) = read_message(&mut stdin())? else {
        bail!("an answer that is no picture");
    };
    let Some((width, height)) = size else {
        return Ok(None);
    };
    let format = cairo::Format::ARgb32;
    let stride = format.stride_for_width(width.try_into()?)?;
    Ok(Some(cairo::ImageSurface::create_for_data(pixels, format, width, height, stride)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page with lines of L's in a Type 3 font, 10 points high, on
    /// baselines that fall differently between the pixels.
    fn type3_pdf() -> Vec<u8> {
        let glyph = "600 0 0 0 480 700 d1 0 0 80 700 re f 0 0 480 75 re f";
        let lines: String = (0..10).map(|i| format!("1 0 0 1 20 {:.2} Tm (LLLLLLLLLL) Tj ", 20.0 + i as f64 * 15.1)).collect();
        let text = format!("BT /F 10 Tf {lines}ET");
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 180]/Contents 4 0 R/Resources<</Font<</F 5 0 R>>>>>>".to_string(),
            format!("<</Length {}>>stream\n{text}\nendstream", text.len()),
            "<</Type/Font/Subtype/Type3/FontBBox[0 0 480 700]/FontMatrix[.001 0 0 .001 0 0]/FirstChar 76/LastChar 76\
             /Widths[600]/Encoding<</Type/Encoding/Differences[76/L]>>/CharProcs<</L 6 0 R>>/Resources<<>>>>"
                .to_string(),
            format!("<</Length {}>>stream\n{glyph}\nendstream", glyph.len()),
        ];
        let mut out = "%PDF-1.4\n".to_string();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
        }
        let xref = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        offsets.iter().for_each(|offset| out += &format!("{offset:010} 00000 n \n"));
        out += &format!("trailer<</Size {}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF", objects.len() + 1);
        out.into_bytes()
    }

    #[test]
    fn small_letters_of_type3_fonts_keep_their_strokes() {
        let doc = poppler::Document::from_bytes(&glib::Bytes::from_owned(type3_pdf()), None).unwrap();
        assert!(has_type3_fonts(&doc));
        // How dark the page is in all, per page point: about the same at
        // any size if nothing is missing.
        let ink = |zoom: f64, times: i32| {
            let (w, h) = ((100.0 * zoom) as i32, (180.0 * zoom) as i32);
            let mut surface = render_one_page(Some(&doc), 0, w, h, zoom, times).unwrap();
            let data = surface.data().unwrap();
            data.as_chunks::<4>().0.iter().map(|p| 255.0 - f64::from(p[1])).sum::<f64>() / (zoom * zoom)
        };
        let whole = ink(16.0, 1);
        for zoom in [0.7, 1.0, 1.25, 1.5, 2.0] {
            let share = ink(zoom, type3_times(zoom)) / whole;
            assert!((0.94..1.05).contains(&share), "at {zoom}: {share}");
        }
    }

    /// Exports a page with a PNG and a JPEG through the real worker, and
    /// looks for them in the PDF: the sandboxed worker can't decode them
    /// itself everywhere, and leaves an empty frame where they are missing.
    #[test]
    fn pictures_are_in_exported_pdfs() {
        use crate::engine::document::{Annotation, AnnotationKind, Color, ImageAnnotation, PagePattern};
        let mut doc = Document::new();
        doc.insert_blank_page(0, 200.0, 100.0, Color::WHITE, PagePattern::Plain, 20.0);
        let pictures: [&[u8]; 2] = [include_bytes!("testdata/red.png"), include_bytes!("testdata/blue.jpg")];
        for (i, bytes) in pictures.into_iter().enumerate() {
            let (x, bytes) = (10.0 + 100.0 * i as f64, bytes.into());
            let image = ImageAnnotation { x, y: 10.0, width: 80.0, height: 80.0, bytes, crop: None };
            let layer = doc.layers.first().map_or(uuid::Uuid::nil(), |l| l.id);
            doc.pages[0].annotations.push(Annotation { id: uuid::Uuid::new_v4(), layer, kind: AnnotationKind::Image(image) });
        }
        let path = std::env::temp_dir().join(format!("inkpdf-export-test-{}.pdf", std::process::id()));
        spawn_export_worker(&doc, &path).expect("exporting");
        let exported = std::fs::read(&path).expect("reading the exported PDF");
        let _ = std::fs::remove_file(&path);

        let pdf = poppler::Document::from_bytes(&glib::Bytes::from_owned(exported), None).unwrap();
        let mut surface = render_one_page(Some(&pdf), 0, 200, 100, 1.0, 1).unwrap();
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        // Blue, green and red in the middle of each picture.
        let at = |x: usize| <[u8; 3]>::try_from(&data[50 * stride + x * 4..][..3]).unwrap();
        let ([_, g, r], [b, g2, _]) = (at(50), at(150));
        assert!(r > 240 && g < 15, "no PNG in the PDF: {:?}", at(50));
        assert!(b > 240 && g2 < 15, "no JPEG in the PDF: {:?}", at(150));
    }

    /// Proves the sandbox actually blocks what it should - not just that
    /// applying it didn't print a warning. Runs `sandbox::run_selftest` in
    /// a real subprocess (applying Landlock/seccomp in this test process
    /// itself would permanently restrict every other test sharing it).
    #[test]
    fn sandbox_blocks_all_but_reading_what_the_system_brings() {
        let output = Command::new(worker_exe_path())
            .arg(SANDBOX_SELFTEST_ARG)
            .output()
            .expect("spawning sandbox selftest");
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(stdout.contains("write: blocked"), "sandbox should block writing outside granted dirs: {stdout}");
        assert!(stdout.contains("exec: blocked"), "sandbox should block executing new processes: {stdout}");
        assert!(stdout.contains("read: allowed"), "sandbox should still allow reading the system's files: {stdout}");
        assert!(stdout.contains("sandbox: applied"), "{stdout}");
        if cfg!(target_os = "linux") {
            assert!(stdout.contains("private: blocked"), "sandbox should block reading the user's files: {stdout}");
            assert!(stdout.contains("network: blocked"), "sandbox should block the network: {stdout}");
        }
        let private = stdout.lines().find_map(|l| l.strip_prefix("private file: ")).expect("where the file is");
        std::fs::remove_file(private).ok();
    }
}
