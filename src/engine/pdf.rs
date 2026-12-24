use std::future::Future;
use std::io::{BufReader, BufWriter};
use std::cell::{Cell, RefCell};
use std::process::Child;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use gtk::cairo;

use crate::engine::ipc::{self, MappedPixels};
use crate::engine::pdf_worker::{RENDER_WORKER_ARG, worker_exe_path};
pub use crate::engine::worker_protocol::OutlineEntry;
use crate::engine::worker_protocol::{RenderRequest, RenderResponse, read_reply, write_message};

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

/// Where a page's pixels are: in the worker's shared memory, mapped here,
/// or copied over the stream.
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

/// The streams to and from one worker, and what it takes to receive the
/// shared memory its pages come in.
struct Io {
    to: BufWriter<ipc::ToWorker>,
    from: BufReader<ipc::FromWorker>,
    peer: ipc::Peer,
    child: Arc<Mutex<Child>>,
}

/// How long a worker may take to read a PDF, and to answer about a page of
/// it, before it is taken to hang. Generous: this is for PDFs made to do
/// that, not for slow computers.
const LOAD_LIMIT: Duration = Duration::from_secs(30);
const ANSWER_LIMIT: Duration = Duration::from_secs(20);

impl Io {
    /// Sends `request` and reads the answer, of a form the worker is only
    /// trusted to give: at most `max_blob` raw bytes come with it, and the
    /// worker is ended if it takes longer than `limit`. With `memory`, the
    /// shared memory the answer is in is handed over first.
    fn ask(&mut self, request: &RenderRequest, blob: &[u8], limit: Duration, max_blob: u64, memory: bool) -> Result<Answer> {
        // After half an answer, there is no telling where the next begins.
        self.exchange(request, blob, limit, max_blob, memory).inspect_err(|_| end(&self.child))
    }

    fn exchange(&mut self, request: &RenderRequest, blob: &[u8], limit: Duration, max_blob: u64, memory: bool) -> Result<Answer> {
        let _watched = Watchdog::start(self.child.clone(), limit)?;
        write_message(&mut self.to, request, blob)?;
        let memory = if memory { ipc::receive_memory(&mut self.from, &self.peer)? } else { None };
        let (response, blob) = read_reply(&mut self.from, max_blob)?;
        Ok(Answer { response, blob, memory })
    }
}

struct Answer {
    response: RenderResponse,
    blob: Vec<u8>,
    memory: Option<ipc::SharedMemory>,
}

/// Ends a worker unless this is dropped within the time given: whoever
/// waits for its answer then finds the stream closed.
struct Watchdog(#[expect(dead_code, reason = "dropping it is the signal")] mpsc::Sender<()>);

impl Watchdog {
    fn start(child: Arc<Mutex<Child>>, limit: Duration) -> Result<Self> {
        let (done, waiting) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdf-watchdog".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                if waiting.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
                    eprintln!("a PDF worker didn't answer in {} s and was ended", limit.as_secs());
                    let _ = lock(&child).kill();
                }
            })
            .context("watching the PDF worker")?;
        Ok(Self(done))
    }
}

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
    child: Arc<Mutex<Child>>,
    io: Arc<Mutex<Io>>,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    page_sizes: Arc<[(f64, f64)]>,
}

/// The renderers for a document's embedded PDFs, in `Document::sources`
/// order, so a `source` index here is the same one `PageKind::Pdf::source`
/// uses: one worker process per PDF, for the PDFs in use.
pub struct PdfDocument {
    sources: Vec<Source>,
    /// Counts up with every use of a worker, to tell which one was used
    /// longest ago.
    uses: Cell<u64>,
}

/// One embedded PDF and its worker, while it has one.
struct Source {
    data: Arc<[u8]>,
    worker: RefCell<Option<Rc<Worker>>>,
    used: Cell<u64>,
    /// How many workers were started for it.
    starts: Cell<u32>,
}

/// At most this many PDFs of a document have a worker at a time: a file can
/// hold any number of them, and each is a process.
const MAX_WORKERS: usize = 12;

/// A PDF whose workers keep dying isn't given more than this many.
const MAX_STARTS: u32 = 5;

impl Source {
    fn new(data: Arc<[u8]>) -> Self {
        Self { data, worker: RefCell::default(), used: Cell::new(0), starts: Cell::new(0) }
    }

    fn has_worker(&self) -> bool {
        self.worker.borrow().is_some()
    }

    /// Its worker, if it has one that can be done without right now.
    fn is_idle(&self) -> bool {
        self.worker.borrow().as_ref().is_some_and(|w| !w.is_rendering())
    }

    /// Its worker, started if it has none (any more).
    fn worker(&self) -> Result<Rc<Worker>> {
        let mut worker = self.worker.borrow_mut();
        if let Some(running) = worker.as_ref().filter(|w| w.is_alive()) {
            return Ok(running.clone());
        }
        // Only what died counts, not a worker given up for another PDF's.
        if worker.take().is_some() {
            self.starts.set(self.starts.get() + 1);
        }
        if self.starts.get() >= MAX_STARTS {
            bail!("this PDF keeps crashing the program part that reads it");
        }
        let started = Rc::new(Worker::spawn(self.data.clone()).inspect_err(|_| self.starts.set(self.starts.get() + 1))?);
        *worker = Some(started.clone());
        Ok(started)
    }
}

impl PdfDocument {
    /// Takes `Arc<[u8]>` (not `Vec<u8>`) so the caller can share the same
    /// buffer with `PdfSource.bytes` instead of duplicating it.
    pub fn from_bytes(data: Arc<[u8]>) -> Result<Self> {
        let mut pdf = Self { sources: Vec::new(), uses: Cell::new(0) };
        pdf.add_source(data)?;
        Ok(pdf)
    }

    /// One renderer per PDF, in the order given; `None` for no PDFs at all.
    /// The first ones are read now, the others once they are needed.
    pub fn from_sources(data: impl IntoIterator<Item = Arc<[u8]>>) -> Result<Option<Self>> {
        let pdf = Self { sources: data.into_iter().map(Source::new).collect(), uses: Cell::new(0) };
        for source in 0..pdf.sources.len().min(MAX_WORKERS / 2) {
            pdf.worker(source)?;
        }
        Ok((!pdf.sources.is_empty()).then_some(pdf))
    }

    /// Loads another PDF and returns the source index it renders under.
    pub fn add_source(&mut self, data: Arc<[u8]>) -> Result<usize> {
        self.sources.push(Source::new(data));
        let index = self.sources.len() - 1;
        self.worker(index).inspect_err(|_| {
            self.sources.pop();
        })?;
        Ok(index)
    }

    pub fn n_sources(&self) -> usize {
        self.sources.len()
    }

    /// The worker of PDF `source`; starting it may end the one of the PDF
    /// that wasn't needed for longest.
    fn worker(&self, source: usize) -> Result<Rc<Worker>> {
        let wanted = self.sources.get(source).ok_or_else(|| anyhow::anyhow!("no embedded PDF #{source}"))?;
        self.uses.set(self.uses.get() + 1);
        wanted.used.set(self.uses.get());
        if !wanted.has_worker() && self.sources.iter().filter(|s| s.has_worker()).count() >= MAX_WORKERS {
            let idle = self.sources.iter().filter(|s| s.is_idle()).min_by_key(|s| s.used.get());
            if let Some(idle) = idle {
                idle.worker.take();
            }
        }
        wanted.worker()
    }

    /// Page count of the first PDF.
    pub fn n_pages(&self) -> usize {
        self.source_page_sizes(0).len()
    }

    /// Size of page `index` of the first PDF. Falls back to A4 for an
    /// out-of-range index rather than panicking.
    pub fn page_size(&self, index: usize) -> (f64, f64) {
        page_size_or_a4(&self.source_page_sizes(0), index)
    }

    /// The page sizes of PDF `source` (empty for an unknown source).
    pub fn source_page_sizes(&self, source: usize) -> Arc<[(f64, f64)]> {
        self.worker(source).map(|w| w.page_sizes.clone()).unwrap_or_default()
    }

    /// The text of page `index` of PDF `source`.
    pub fn page_text(&self, source: usize, index: usize) -> Result<PageText> {
        self.worker(source)?.page_text(index)
    }

    /// Whether a worker is rendering or about to: asking it for text now
    /// would wait for that.
    pub fn is_rendering(&self) -> bool {
        self.sources.iter().any(|s| s.worker.borrow().as_ref().is_some_and(|w| w.is_rendering()))
    }

    /// The table of contents of PDF `source` (empty if it has none).
    pub fn outline(&self, source: usize) -> Result<Vec<OutlineEntry>> {
        self.worker(source)?.outline()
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
        match self.worker(source) {
            Ok(worker) => worker.queue_render(Job { index, width, height, zoom, urgency, ticket, done }),
            Err(err) => {
                let _ = done.send(Err(err));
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
        self.worker(source)?.render_page_argb(index, width, height, zoom)
    }
}

impl Worker {
    fn spawn(data: Arc<[u8]>) -> Result<Self> {
        let (child, peer, to, from) = ipc::spawn_worker(&worker_exe_path(), RENDER_WORKER_ARG)?;
        let child = Arc::new(Mutex::new(child));
        let mut io = Io { to: BufWriter::new(to), from: BufReader::new(from), peer, child: child.clone() };
        // Ended with this, should anything below fail.
        let ended = EndOnDrop(Some(child.clone()));

        let began = std::time::Instant::now();
        let resp = io.ask(&RenderRequest::Load, &data, LOAD_LIMIT, 0, false).context("could not open PDF")?.response;
        if let RenderResponse::Loaded { page_sizes, unprotected } = &resp {
            if let Some(reason) = unprotected {
                note_unprotected(reason);
            }
            crate::perf!(
                "PDF loaded: {} pages, {:.1} MB, {:.1} ms (worker started and parsed it)",
                page_sizes.len(),
                data.len() as f64 / 1e6,
                crate::engine::perf::ms(began.elapsed())
            );
        }
        let page_sizes = match resp {
            RenderResponse::Loaded { page_sizes, .. } => page_sizes.into_iter().map(plausible_size).collect(),
            RenderResponse::Error(msg) => bail!("could not open PDF: {msg}"),
            _ => bail!("unexpected worker response to Load"),
        };

        let io = Arc::new(Mutex::new(io));
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        {
            let (io, queue) = (io.clone(), queue.clone());
            std::thread::Builder::new()
                .name("pdf-render".into())
                .spawn(move || render_thread(&io, &queue))
                .context("starting the render thread")?;
        }
        ended.keep();
        Ok(Self { child, io, queue, page_sizes })
    }

    fn is_alive(&self) -> bool {
        matches!(lock(&self.child).try_wait(), Ok(None))
    }

    fn io(&self) -> MutexGuard<'_, Io> {
        lock(&self.io)
    }

    fn is_rendering(&self) -> bool {
        let waiting = lock(&self.queue.0).jobs.iter().any(|job| !job.ticket.cancelled());
        waiting || matches!(self.io.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    fn queue_render(&self, job: Job) {
        let (queue, wake) = &*self.queue;
        lock(queue).jobs.push(job);
        wake.notify_one();
    }

    fn page_text(&self, index: usize) -> Result<PageText> {
        match self.io().ask(&RenderRequest::PageText { page_index: index }, &[], ANSWER_LIMIT, 0, false)?.response {
            RenderResponse::Text { text, boxes } => Ok(PageText::from_layout(&text, &boxes)),
            RenderResponse::Error(msg) => bail!("reading page text failed: {msg}"),
            _ => bail!("unexpected worker response to PageText"),
        }
    }

    fn outline(&self) -> Result<Vec<OutlineEntry>> {
        match self.io().ask(&RenderRequest::Outline, &[], ANSWER_LIMIT, 0, false)?.response {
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
    // The picture asked for is the only one taken: its size says how many
    // bytes there have to be.
    let wanted_stride = cairo::Format::ARgb32.stride_for_width(width.max(0) as u32)?;
    let len = wanted_stride as usize * height.max(0) as usize;
    let request = RenderRequest::RenderPage { page_index: index, width, height, zoom };
    let Answer { response, blob, memory } = io.ask(&request, &[], ANSWER_LIMIT, len as u64, true)?;
    match response {
        RenderResponse::Rendered { width: w, height: h, stride, millis } => {
            if (w, h, stride) != (width, height, wanted_stride) || len == 0 {
                bail!("the worker rendered a page of another size than asked for");
            }
            let data = match memory {
                Some(memory) => Pixels::Mapped(MappedPixels::map(&memory, len)?),
                None if blob.len() == len => Pixels::Copied(blob),
                None => bail!("the worker sent only part of a page"),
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
        end(&self.child);
    }
}

/// Ends a worker's process and waits until it is gone.
fn end(child: &Mutex<Child>) {
    let mut child = lock(child);
    let _ = child.kill();
    let _ = child.wait();
}

/// Ends a worker when dropped, unless it is to be kept.
struct EndOnDrop(Option<Arc<Mutex<Child>>>);

impl EndOnDrop {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        if let Some(child) = &self.0 {
            end(child);
        }
    }
}

/// Why PDFs are read without the full sandbox on this system, if so.
static UNPROTECTED: Mutex<Option<String>> = Mutex::new(None);

fn note_unprotected(reason: &str) {
    let reason: String = reason.chars().filter(|c| !c.is_control()).take(200).collect();
    lock(&UNPROTECTED).get_or_insert(reason);
}

/// What the first worker without the full sandbox said it lacks.
pub fn unprotected() -> Option<String> {
    lock(&UNPROTECTED).clone()
}

/// A page's size as the worker says, if a page can have it.
fn plausible_size((w, h): (f64, f64)) -> (f64, f64) {
    let plausible = |side: f64| side > 0.0 && side <= 1e6;
    if plausible(w) && plausible(h) { (w, h) } else { page_size_or_a4(&[], 0) }
}

fn page_size_or_a4(sizes: &[(f64, f64)], index: usize) -> (f64, f64) {
    sizes.get(index).copied().unwrap_or((595.0, 842.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_pdf() -> Arc<[u8]> {
        let surface = cairo::PdfSurface::for_stream(200.0, 100.0, Vec::new()).unwrap();
        cairo::Context::new(&surface).unwrap().show_page().unwrap();
        let bytes = surface.finish_output_stream().unwrap().downcast::<Vec<u8>>().unwrap();
        (*bytes).into()
    }

    #[test]
    fn many_pdfs_share_a_few_workers() {
        let data = a_pdf();
        let count = MAX_WORKERS + 5;
        let pdf = PdfDocument::from_sources((0..count).map(|_| data.clone())).unwrap().unwrap();
        let running = || pdf.sources.iter().filter(|s| s.has_worker()).count();
        assert!(running() < MAX_WORKERS);
        for source in (0..count).chain(0..count) {
            pdf.render_page_argb(source, 0, 20, 10, 0.1).unwrap();
            assert!(running() <= MAX_WORKERS);
        }
    }

    #[test]
    fn a_worker_that_died_or_hangs_is_replaced() {
        let pdf = PdfDocument::from_bytes(a_pdf()).unwrap();
        let worker = pdf.worker(0).unwrap();
        // Out of time at once: ended, and the answer never comes.
        let mut io = worker.io();
        let slow = RenderRequest::RenderPage { page_index: 0, width: 8000, height: 4000, zoom: 40.0 };
        assert!(io.ask(&slow, &[], Duration::ZERO, 0, true).is_err());
        drop(io);
        assert!(pdf.page_text(0, 0).is_ok(), "a new worker answers");
        for _ in 0..MAX_STARTS + 1 {
            let _ = pdf.worker(0).map(|w| end(&w.child));
        }
        assert!(pdf.page_text(0, 0).is_err(), "not for ever");
    }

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
        assert!(matches!(raster.data, Pixels::Mapped(_)), "the pixels come in the worker's shared memory");
        let mut surface = raster.into_surface().unwrap();
        // Drawn on here without the worker's memory changing.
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
    fn page_size_falls_back_instead_of_panicking_on_out_of_range_index() {
        assert_eq!(page_size_or_a4(&[(100.0, 200.0)], 5), (595.0, 842.0));
        assert_eq!(page_size_or_a4(&[(100.0, 200.0)], 0), (100.0, 200.0));
    }
}
