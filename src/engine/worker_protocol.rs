//! Wire format shared by the main process and the sandboxed PDF workers
//! (`engine::pdf_worker`): a small JSON "header" for the message shape plus
//! an optional raw binary blob (PDF bytes, a rendered pixel buffer, or a
//! serialized `Document`) - large payloads go through the blob rather than
//! JSON, which would bloat them ~3-4x as a number-per-byte array.

use std::io::{Read, Write};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Requests understood by the long-lived render worker (one per open PDF
/// tab): load the document once, then repeatedly rasterize pages for
/// on-screen display.
#[derive(Serialize, Deserialize)]
pub enum RenderRequest {
    /// The PDF bytes to parse follow as the message's raw blob.
    Load,
    /// Renders one page at the given device-pixel size (the caller controls
    /// resolution via `width`/`height`/`zoom`, matching what the on-screen
    /// cache needs).
    RenderPage { page_index: usize, width: i32, height: i32, zoom: f64 },
    /// The text on one page, with where each character sits.
    PageText { page_index: usize },
    /// The PDF's table of contents (its outline).
    Outline,
}

/// One entry of a PDF's table of contents: how deep it is nested (0 at the
/// top), its title, the page it leads to (from 0) if it leads to one, and
/// where on that page (points from its top) if it says.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OutlineEntry {
    pub depth: usize,
    pub title: String,
    pub page: Option<usize>,
    #[serde(default)]
    pub top: Option<f64>,
}

#[derive(Serialize, Deserialize)]
pub enum RenderResponse {
    /// `unprotected`: what of the sandbox could not be set up, if anything
    /// (see `engine::sandbox`).
    Loaded {
        page_sizes: Vec<(f64, f64)>,
        #[serde(default)]
        unprotected: Option<String>,
    },
    /// Premultiplied ARGB32 pixels, `stride` bytes per row (matches
    /// `cairo::Format::ARgb32`/`ImageSurface::stride`): in the shared
    /// memory handed over just before this message (see `engine::ipc`), or
    /// else as the raw blob.
    /// `millis`: how long the worker took to render it.
    Rendered {
        width: i32,
        height: i32,
        stride: i32,
        #[serde(default)]
        millis: f64,
    },
    /// A page's text and, for each of its characters in order, its box
    /// `(x1, y1, x2, y2)` in page points from the top-left corner.
    Text { text: String, boxes: Vec<(f32, f32, f32, f32)> },
    Outline { entries: Vec<OutlineEntry> },
    Error(String),
}

/// Request understood by the short-lived export worker: flatten a whole
/// document (background pages + every annotation) into a real PDF file at
/// the destination path given on its command line.
#[derive(Serialize, Deserialize)]
pub enum ExportRequest {
    /// The `Document` to flatten (JSON-serialized) follows as the raw blob.
    Export,
    /// The answer to `ExportResponse::Picture`: its size, with its pixels
    /// (cairo's ARGB32) as the raw blob. `None` if it doesn't decode.
    Picture(Option<(i32, i32)>),
}

#[derive(Serialize, Deserialize)]
pub enum ExportResponse {
    /// Asks for picture `.0` of the document (see `Document::pictures`),
    /// decoded: the libraries that decode them may start a program of their
    /// own to do so, which the worker's sandbox forbids.
    Picture(usize),
    Done,
    Error(String),
}

/// Refuses to read a message whose header or blob claims to be larger than
/// this - mirrors `storage`'s gzip-bomb cap: a worker (or, in principle, a
/// compromised one) shouldn't be able to make its counterpart allocate an
/// unbounded amount of memory just by claiming a huge length.
const MAX_MESSAGE_BYTES: u64 = 1024 * 1024 * 1024;

/// The longest header the app takes from a render worker: a page's text
/// with a box for each letter is the longest there is.
const MAX_REPLY_HEADER: u64 = 128 * 1024 * 1024;

/// Writes `header` (JSON) then `blob` (raw bytes), each length-prefixed.
pub fn write_message<H: Serialize, W: Write>(w: &mut W, header: &H, blob: &[u8]) -> Result<()> {
    let json = serde_json::to_vec(header).context("serializing worker message header")?;
    w.write_all(&(json.len() as u32).to_le_bytes())?;
    w.write_all(&json)?;
    w.write_all(&(blob.len() as u64).to_le_bytes())?;
    w.write_all(blob)?;
    w.flush()?;
    Ok(())
}

/// Reads back a `(header, blob)` pair written by `write_message`.
pub fn read_message<H: for<'de> Deserialize<'de>, R: Read>(r: &mut R) -> Result<(H, Vec<u8>)> {
    read_capped(r, MAX_MESSAGE_BYTES, MAX_MESSAGE_BYTES)
}

/// `read_message` for what a worker answers the app: with at most
/// `max_blob` raw bytes.
pub fn read_reply<H: for<'de> Deserialize<'de>, R: Read>(r: &mut R, max_blob: u64) -> Result<(H, Vec<u8>)> {
    read_capped(r, MAX_REPLY_HEADER, max_blob)
}

fn read_capped<H: for<'de> Deserialize<'de>, R: Read>(r: &mut R, max_header: u64, max_blob: u64) -> Result<(H, Vec<u8>)> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).context("reading worker message header length")?;
    let header_len = u32::from_le_bytes(len_buf) as u64;
    if header_len > max_header {
        bail!("worker message header implausibly large ({header_len} bytes)");
    }
    let mut header_buf = vec![0u8; header_len as usize];
    r.read_exact(&mut header_buf).context("reading worker message header")?;
    let header = serde_json::from_slice(&header_buf).context("parsing worker message header")?;

    let mut blob_len_buf = [0u8; 8];
    r.read_exact(&mut blob_len_buf).context("reading worker message blob length")?;
    let blob_len = u64::from_le_bytes(blob_len_buf);
    if blob_len > max_blob {
        bail!("worker message blob exceeds the size cap ({blob_len} bytes)");
    }
    let mut blob = vec![0u8; blob_len as usize];
    r.read_exact(&mut blob).context("reading worker message blob")?;
    Ok((header, blob))
}
