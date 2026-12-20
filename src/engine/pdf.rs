use std::future::Future;
use std::io::{BufReader, BufWriter};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use gtk::cairo;

use crate::engine::pdf_worker::{RENDER_WORKER_ARG, worker_exe_path};
pub use crate::engine::worker_protocol::OutlineEntry;
use crate::engine::worker_protocol::{
    MappedPixels, RenderRequest, RenderResponse, read_message, recv_fd, write_message,
};

/// A character's box `[x1, y1, x2, y2]` in page points: single precision
/// is plenty on a page, and keeps a long document's text half the size.
pub type CharBox = [f32; 4];

/// The text of one PDF page: each character with its box, from the
/// top-left corner, in reading order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageText {
    pub chars: Vec<(char, CharBox)>,
}

impl PageText {
    /// Pairs poppler's text with its per-character boxes; characters past
    /// the end of the boxes (there shouldn't be any) are dropped.
    pub fn from_layout(text: &str, boxes: &[(f32, f32, f32, f32)]) -> Self {
        let chars = text
            .chars()
            .zip(boxes.iter())
            .map(|(ch, &(x1, y1, x2, y2))| (ch, [x1, y1, x2, y2]))
            .collect();
        Self { chars }
    }

    pub fn text(&self) -> String {
        self.chars.iter().map(|(ch, _)| *ch).collect()
    }
}

/// A page rendered by a worker: ARGB32 pixels, `stride` bytes a row.
pub struct Raster {
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub data: Pixels,
}

/// Where a page's pixels are: in the worker's memory file, mapped here, or
/// copied over the stream.
pub enum Pixels {
    Mapped(MappedPixels),
    Copied(Vec<u8>),
}

impl AsMut<[u8]> for Pixels {
    fn as_mut(&mut self) -> &mut [u8] {
        match self {
            Pixels::Mapped(mapped) => mapped.as_mut(),
            Pixels::Copied(bytes) => bytes,
        }
    }
}

impl Raster {
    /// The pixels as a surface, without copying them.
    pub fn into_surface(self) -> Result<cairo::ImageSurface> {
        cairo::ImageSurface::create_for_data(self.data, cairo::Format::ARgb32, self.width, self.height, self.stride)
            .map_err(|e| anyhow::anyhow!("building surface from worker output: {e}"))
    }
}

/// Calls off a render asked for with `PdfDocument::render_later`; one
/// called off before its turn is never rendered.
#[derive(Clone, Default, Debug)]
pub struct RenderTicket(Arc<AtomicBool>);

impl RenderTicket {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// How soon a render is wanted: for a page in view, or one near it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Urgency {
    Soon,
    Now,
}

type Io = (BufWriter<UnixStream>, BufReader<UnixStream>);

/// A render waiting for the worker's render thread.
struct Job {
    index: usize,
    width: i32,
    height: i32,
    zoom: f64,
    urgency: Urgency,
    ticket: RenderTicket,
    done: futures_channel::oneshot::Sender<Result<Raster>>,
}

/// The renders waiting for one worker, and whether it is gone.
#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    closed: bool,
}

/// One sandboxed render worker with one PDF loaded (see
/// `engine::pdf_worker::run_render_worker`): a malicious/malformed PDF
/// exploiting a bug in poppler's C++ parser can't do anything with the
/// app's own privileges - the worker never gets filesystem write/execute
/// access at all. Spawned on `spawn`, killed on `Drop`.
///
/// Renders asked for with `render_later` are done by a thread of the
/// worker's own, so the window never waits for one; the rest (text,
/// contents, renders done at once) take turns with it on the pipe.
struct Worker {
    child: Child,
    io: Arc<Mutex<Io>>,
    queue: Arc<(Mutex<Queue>, Condvar)>,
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

    /// Has page `index` of PDF `source` rendered at `width x height` pixels
    /// in the background; the result comes when it is done (an error if it
    /// failed, `None` if it was called off with `ticket` first). Urgent
    /// renders come first, the latest asked for first among them.
    pub fn render_later(
        &self,
        source: usize,
        index: usize,
        (width, height): (i32, i32),
        zoom: f64,
        urgency: Urgency,
        ticket: RenderTicket,
    ) -> impl Future<Output = Option<Result<Raster>>> + use<> {
        let (done, result) = futures_channel::oneshot::channel();
        match self.sources.get(source) {
            Some(worker) => worker.queue_render(Job { index, width, height, zoom, urgency, ticket, done }),
            None => {
                let _ = done.send(Err(anyhow::anyhow!("no embedded PDF #{source}")));
            }
        }
        async move { result.await.ok() }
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
        // A Unix socket as the worker's stdin and stdout rather than two
        // pipes: it can pass the memory files rendered pages come in.
        let (ours, theirs) = UnixStream::pair().context("making the worker's socket")?;
        let child = Command::new(worker_exe_path())
            .arg(RENDER_WORKER_ARG)
            .stdin(Stdio::from(OwnedFd::from(theirs.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(theirs)))
            .stderr(Stdio::inherit())
            .spawn()
            .context("spawning sandboxed PDF render worker")?;
        let mut stdin = BufWriter::new(ours.try_clone()?);
        let mut stdout = BufReader::new(ours);

        let began = std::time::Instant::now();
        write_message(&mut stdin, &RenderRequest::Load, &data)?;
        let (resp, _): (RenderResponse, Vec<u8>) = read_message(&mut stdout)?;
        if let RenderResponse::Loaded { page_sizes } = &resp {
            crate::perf!(
                "PDF loaded: {} pages, {:.1} MB, {:.1} ms (worker started and parsed it)",
                page_sizes.len(),
                data.len() as f64 / 1e6,
                crate::engine::perf::ms(began.elapsed())
            );
        }
        let page_sizes = match resp {
            RenderResponse::Loaded { page_sizes } => page_sizes,
            RenderResponse::Error(msg) => bail!("could not open PDF: {msg}"),
            _ => bail!("unexpected worker response to Load"),
        };

        let io = Arc::new(Mutex::new((stdin, stdout)));
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        {
            let (io, queue) = (io.clone(), queue.clone());
            std::thread::Builder::new()
                .name("pdf-render".into())
                .spawn(move || render_thread(&io, &queue))
                .context("starting the render thread")?;
        }
        Ok(Self { child, io, queue, page_sizes })
    }

    fn io(&self) -> MutexGuard<'_, Io> {
        lock(&self.io)
    }

    fn queue_render(&self, job: Job) {
        let (queue, wake) = &*self.queue;
        lock(queue).jobs.push(job);
        wake.notify_one();
    }

    fn page_text(&self, index: usize) -> Result<PageText> {
        let mut io = self.io();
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
        let mut io = self.io();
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
        render_raster(&mut self.io(), index, width, height, zoom)?.into_surface()
    }
}

/// Takes `mutex` even if a thread panicked holding it: what it guards (a
/// pipe, a list) is still usable, and a broken pipe shows as an error.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn render_raster(io: &mut Io, index: usize, width: i32, height: i32, zoom: f64) -> Result<Raster> {
    let began = std::time::Instant::now();
    let (stdin, stdout) = io;
    write_message(stdin, &RenderRequest::RenderPage { page_index: index, width, height, zoom }, &[])?;
    // The byte that may carry the memory file comes first, read straight
    // off the socket: nothing may sit read ahead in the buffer.
    if !stdout.buffer().is_empty() {
        bail!("the worker sent more than it was asked for");
    }
    let file = recv_fd(stdout.get_ref().as_raw_fd())?;
    let (resp, data): (RenderResponse, Vec<u8>) = read_message(stdout)?;
    match resp {
        RenderResponse::Rendered { width, height, stride, millis } => {
            let data = match file {
                Some(file) => {
                    if width <= 0 || height <= 0 || stride < width.saturating_mul(4) {
                        bail!("the worker rendered a page of an impossible size");
                    }
                    Pixels::Mapped(MappedPixels::map(&file, stride as usize * height as usize)?)
                }
                None => Pixels::Copied(data),
            };
            crate::perf!(
                "page {} rendered at {}x{}: {:.1} ms in the worker, {:.1} ms in all ({})",
                index + 1,
                width,
                height,
                millis,
                crate::engine::perf::ms(began.elapsed()),
                if matches!(data, Pixels::Mapped(_)) { "shared memory" } else { "copied" }
            );
            Ok(Raster { width, height, stride, data })
        }
        RenderResponse::Error(msg) => bail!("render failed: {msg}"),
        _ => bail!("unexpected worker response to RenderPage"),
    }
}

/// A worker's render thread: does the renders queued for it, the most
/// urgent and latest first, until the worker is gone.
fn render_thread(io: &Mutex<Io>, queue: &(Mutex<Queue>, Condvar)) {
    let (queue, wake) = queue;
    loop {
        let job = {
            let mut q = lock(queue);
            loop {
                q.jobs.retain(|job| !job.ticket.cancelled() && !job.done.is_canceled());
                if q.closed {
                    return;
                }
                if let Some(i) = next_job(&q.jobs) {
                    break q.jobs.remove(i);
                }
                q = wake.wait(q).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        if job.ticket.cancelled() {
            continue;
        }
        let result = render_raster(&mut lock(io), job.index, job.width, job.height, job.zoom);
        let _ = job.done.send(result);
    }
}

/// Which of `jobs` to do next: the most urgent; among those, the latest
/// asked for.
fn next_job(jobs: &[Job]) -> Option<usize> {
    jobs.iter().enumerate().max_by_key(|(i, job)| (job.urgency, *i)).map(|(i, _)| i)
}

impl Drop for Worker {
    fn drop(&mut self) {
        {
            let (queue, wake) = &*self.queue;
            let mut q = lock(queue);
            q.closed = true;
            q.jobs.clear();
            wake.notify_all();
        }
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
        let (ch, [x1, y1, x2, y2]) = text.chars[0];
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
    fn renders_in_view_come_first_the_latest_first_and_called_off_ones_never() {
        let job = |index, urgency| Job {
            index,
            width: 1,
            height: 1,
            zoom: 1.0,
            urgency,
            ticket: RenderTicket::default(),
            done: futures_channel::oneshot::channel().0,
        };
        let jobs = vec![job(0, Urgency::Soon), job(1, Urgency::Now), job(2, Urgency::Now), job(3, Urgency::Soon)];
        assert_eq!(next_job(&jobs).map(|i| jobs[i].index), Some(2));
        assert_eq!(next_job(&jobs[..1]), Some(0));
        assert_eq!(next_job(&[]), None);

        let pdf = PdfDocument::from_bytes(pdf_with_text("Hello").into()).unwrap();
        let context = gtk::glib::MainContext::new();
        let raster = context
            .block_on(pdf.render_later(0, 0, (60, 80), 0.1, Urgency::Now, RenderTicket::default()))
            .expect("not called off")
            .expect("rendered");
        assert_eq!((raster.width, raster.height), (60, 80));
        assert!(matches!(raster.data, Pixels::Mapped(_)), "the pixels come in the worker's memory file");
        let mut surface = raster.into_surface().unwrap();
        // Drawn on here without the worker's file changing (it is sealed).
        let c = cairo::Context::new(&surface).unwrap();
        c.set_source_rgb(0.0, 0.0, 0.0);
        c.paint().unwrap();
        drop(c);
        assert_eq!(surface.data().unwrap()[0..4], [0, 0, 0, 255]);

        let called_off = RenderTicket::default();
        called_off.cancel();
        assert!(context.block_on(pdf.render_later(0, 0, (60, 80), 0.1, Urgency::Now, called_off)).is_none());
        assert!(context.block_on(pdf.render_later(7, 0, (60, 80), 0.1, Urgency::Now, RenderTicket::default())).unwrap().is_err());
    }

    #[test]
    fn only_a_memory_file_sealed_against_shrinking_and_big_enough_is_mapped() {
        use std::os::fd::FromRawFd;
        let file = |len: i64, seals: i32| unsafe {
            let fd = OwnedFd::from_raw_fd(libc::memfd_create(c"test".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING));
            assert_eq!(libc::ftruncate(fd.as_raw_fd(), len), 0);
            if seals != 0 {
                assert_eq!(libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals), 0);
            }
            fd
        };
        assert!(MappedPixels::map(&file(4096, 0), 4096).is_err(), "could shrink");
        assert!(MappedPixels::map(&file(1024, libc::F_SEAL_SHRINK), 4096).is_err(), "too small");
        assert!(MappedPixels::map(&file(4096, libc::F_SEAL_SHRINK), 0).is_err());
        let mut pixels = MappedPixels::map(&file(4096, libc::F_SEAL_SHRINK | libc::F_SEAL_WRITE), 4096).unwrap();
        pixels.as_mut()[4095] = 7;
        assert_eq!(pixels.as_mut().len(), 4096);
    }

    #[test]
    fn page_size_falls_back_instead_of_panicking_on_out_of_range_index() {
        assert_eq!(page_size_or_a4(&[(100.0, 200.0)], 5), (595.0, 842.0));
        assert_eq!(page_size_or_a4(&[(100.0, 200.0)], 0), (100.0, 200.0));
    }
}
