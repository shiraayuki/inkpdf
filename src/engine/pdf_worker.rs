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
//! each one's sandbox tight: the render worker never gets any filesystem
//! write access at all, and the export worker only ever gets write access
//! to the one path it was told to write to.

use std::io::{Write, stdin, stdout};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use gtk::cairo;
use gtk::glib;

use crate::engine::document::Document;
use crate::engine::sandbox;
use crate::engine::worker_protocol::{
    ExportRequest, ExportResponse, OutlineEntry, RenderRequest, RenderResponse, read_message, send_fd, write_message,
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
        .map(|dir| dir.join("inkpdf"))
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
    drop(stdin); // EOF, so the worker's single read_message call unblocks

    let (resp, _): (ExportResponse, Vec<u8>) = read_message(&mut stdout)?;
    child.wait().ok();
    match resp {
        ExportResponse::Done => Ok(()),
        ExportResponse::Error(msg) => bail!("{msg}"),
    }
}

/// Entry point when re-invoked with [`RENDER_WORKER_ARG`]. Never returns
/// normally - exits once the parent closes its end of the pipe (the tab
/// closed, or the app quit).
pub fn run_render_worker() -> ! {
    sandbox::apply(&[]);

    let mut stdin = stdin().lock();
    // Rust's stdout writes out at every newline - in a page's pixels, every
    // 0x0A byte. Buffered, a reply goes out in a few big writes.
    let mut stdout = std::io::BufWriter::with_capacity(1 << 16, stdout().lock());
    let mut doc: Option<poppler::Document> = None;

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
                        RenderResponse::Loaded { page_sizes }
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
                let millis = || began.elapsed().as_secs_f64() * 1000.0;
                // Into a memory file handed over whole, if it can be made;
                // else through the stream. Either way the byte that may
                // carry the file comes first.
                if let Ok((file, stride)) = render_to_memory_file(doc.as_ref(), page_index, width, height, zoom) {
                    let millis = millis();
                    if send_fd(std::io::stdout().as_raw_fd(), Some(&file)).is_err() {
                        std::process::exit(0);
                    }
                    let _ = write_message(&mut stdout, &RenderResponse::Rendered { width, height, stride, millis }, &[]);
                    continue;
                }
                if send_fd(std::io::stdout().as_raw_fd(), None).is_err() {
                    std::process::exit(0);
                }
                match render_one_page(doc.as_ref(), page_index, width, height, zoom) {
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
) -> Result<cairo::ImageSurface> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)?;
    paint_page(doc, page_index, &surface, zoom)?;
    Ok(surface)
}

/// Paints page `page_index` of `doc` onto `surface` at `zoom`, on white.
fn paint_page(doc: Option<&poppler::Document>, page_index: usize, surface: &cairo::ImageSurface, zoom: f64) -> Result<()> {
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

/// Renders the page into a fresh memory file, so the pixels reach the main
/// process without being copied (see `worker_protocol::MappedPixels`):
/// returned sealed - it can no longer be written, grown or shrunk - with
/// its stride.
fn render_to_memory_file(
    doc: Option<&poppler::Document>,
    page_index: usize,
    width: i32,
    height: i32,
    zoom: f64,
) -> Result<(OwnedFd, i32)> {
    let stride = cairo::Format::ARgb32.stride_for_width(width.max(0) as u32)?;
    let len = stride as usize * height.max(0) as usize;
    if width <= 0 || height <= 0 {
        bail!("nothing to render");
    }
    // SAFETY: memfd_create/ftruncate/mmap/fcntl on a descriptor owned here;
    // the surface over the mapping is finished before it is unmapped.
    unsafe {
        let raw = libc::memfd_create(c"inkpdf-page".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
        if raw < 0 {
            bail!("memfd_create: {}", std::io::Error::last_os_error());
        }
        let file = OwnedFd::from_raw_fd(raw);
        if libc::ftruncate(file.as_raw_fd(), len as libc::off_t) != 0 {
            bail!("ftruncate: {}", std::io::Error::last_os_error());
        }
        let map = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), 0);
        if map == libc::MAP_FAILED {
            bail!("mmap: {}", std::io::Error::last_os_error());
        }
        let painted = cairo::ImageSurface::create_for_data_unsafe(map.cast(), cairo::Format::ARgb32, width, height, stride)
            .map_err(anyhow::Error::from)
            .and_then(|surface| {
                let painted = paint_page(doc, page_index, &surface, zoom);
                surface.finish();
                painted
            });
        libc::munmap(map, len);
        painted?;
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
        if libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) != 0 {
            bail!("sealing: {}", std::io::Error::last_os_error());
        }
        Ok((file, stride))
    }
}

/// Entry point when re-invoked with [`EXPORT_WORKER_ARG`]. Sandboxed with
/// write access scoped to `dest`'s parent directory only - reads exactly
/// one request, does the job, replies once, and exits.
pub fn run_export_worker(dest: PathBuf) -> ! {
    let write_dir = dest.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    sandbox::apply(&[&write_dir]);

    let mut stdin = stdin().lock();
    let mut stdout = stdout().lock();

    let result: Result<()> = (|| {
        let (_req, blob): (ExportRequest, Vec<u8>) = read_message(&mut stdin)?;
        let doc: Document = crate::engine::storage::from_bytes(&blob).context("parsing document to export")?;
        // Reaches into `ui::canvas` for the actual drawing code (annotation
        // rendering, page patterns, math/markdown layout) rather than
        // duplicating ~thousands of lines of pure-Cairo logic that happens
        // to live there; it's `pub(crate)`-scoped and doesn't touch GTK
        // widgets, only `cairo::Context` and the document model.
        crate::ui::canvas::render_document_to_pdf_local(&doc, &dest)
    })();

    let resp = match result {
        Ok(()) => ExportResponse::Done,
        Err(e) => ExportResponse::Error(format!("{e:#}")),
    };
    let _ = write_message(&mut stdout, &resp, &[]);
    let _ = stdout.flush();
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Proves the sandbox actually blocks what it should - not just that
    /// applying it didn't print a warning. Runs `sandbox::run_selftest` in
    /// a real subprocess (applying Landlock/seccomp in this test process
    /// itself would permanently restrict every other test sharing it).
    #[test]
    fn sandbox_blocks_write_and_exec_but_not_read() {
        let output = Command::new(worker_exe_path())
            .arg(SANDBOX_SELFTEST_ARG)
            .output()
            .expect("spawning sandbox selftest");
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(stdout.contains("write: blocked"), "sandbox should block writing outside granted dirs: {stdout}");
        assert!(stdout.contains("exec: blocked"), "sandbox should block executing new processes: {stdout}");
        assert!(stdout.contains("read: allowed"), "sandbox should still allow plain reads: {stdout}");
    }
}
