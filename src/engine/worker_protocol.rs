//! Wire format shared by the main process and the sandboxed PDF workers
//! (`engine::pdf_worker`): a small JSON "header" for the message shape plus
//! an optional raw binary blob (PDF bytes, a rendered pixel buffer, or a
//! serialized `Document`) - large payloads go through the blob rather than
//! JSON, which would bloat them ~3-4x as a number-per-byte array.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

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
    Loaded { page_sizes: Vec<(f64, f64)> },
    /// Premultiplied ARGB32 pixels, `stride` bytes per row (matches
    /// `cairo::Format::ARgb32`/`ImageSurface::stride`): in the sealed memory
    /// file passed just before this message (see `send_fd`), or else as
    /// the raw blob.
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
}

#[derive(Serialize, Deserialize)]
pub enum ExportResponse {
    Done,
    Error(String),
}

/// Refuses to read a message whose header or blob claims to be larger than
/// this - mirrors `storage`'s gzip-bomb cap: a worker (or, in principle, a
/// compromised one) shouldn't be able to make its counterpart allocate an
/// unbounded amount of memory just by claiming a huge length.
const MAX_MESSAGE_BYTES: u64 = 1024 * 1024 * 1024;

/// Sends one byte over the Unix socket `socket`, with `fd` passed along if
/// given - the receiver gets its own descriptor for the same file.
pub fn send_fd(socket: RawFd, fd: Option<&OwnedFd>) -> std::io::Result<()> {
    let mut byte = [u8::from(fd.is_some())];
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
    let mut control = [0u8; 64];
    // SAFETY: plain sendmsg(2) on buffers that outlive the call; the
    // control message is laid out with the CMSG_* macros inside `control`,
    // which is big enough for one descriptor.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        if let Some(fd) = fd {
            let space = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as usize;
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>(), fd.as_raw_fd());
        }
        loop {
            if libc::sendmsg(socket, &msg, libc::MSG_NOSIGNAL) == 1 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

/// Receives the byte `send_fd` sent over `socket`, and the descriptor
/// passed along with it, if any.
pub fn recv_fd(socket: RawFd) -> Result<Option<OwnedFd>> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
    let mut control = [0u8; 64];
    // SAFETY: plain recvmsg(2) into buffers that outlive the call; every
    // descriptor the kernel passed is taken into an `OwnedFd` (so closed
    // if it isn't the one expected).
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = control.len() as _;
        let got = loop {
            let got = libc::recvmsg(socket, &mut msg, libc::MSG_CMSG_CLOEXEC);
            if got >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break got;
            }
        };
        if got != 1 {
            bail!("the worker hung up ({})", std::io::Error::last_os_error());
        }
        let mut fds = Vec::new();
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                let count = ((*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(data.add(i))));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
        if msg.msg_flags & libc::MSG_CTRUNC != 0 || fds.len() > 1 || fds.len() != usize::from(byte[0] == 1) {
            bail!("the worker passed {} descriptors where it said {}", fds.len(), byte[0]);
        }
        Ok(fds.pop())
    }
}

/// Pixels the PDF worker rendered into a memory file, mapped into this
/// process: privately, so drawing on them changes nothing for the worker.
pub struct MappedPixels {
    ptr: std::ptr::NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping belongs to this value alone; nothing else reads or
// writes it through another pointer.
unsafe impl Send for MappedPixels {}

impl MappedPixels {
    /// Maps the first `len` bytes of the memory file `fd`. Refused unless
    /// the file is sealed against shrinking and at least `len` long - a
    /// file that could shrink under the mapping would crash this process
    /// on the next read.
    pub fn map(fd: &OwnedFd, len: usize) -> Result<Self> {
        if len == 0 {
            bail!("nothing to map");
        }
        // SAFETY: fcntl/fstat/mmap on a descriptor we own; the mapping is
        // checked for failure and only kept as long as `Self`.
        unsafe {
            let seals = libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS);
            if seals < 0 || seals & libc::F_SEAL_SHRINK == 0 {
                bail!("the worker's memory file is not sealed against shrinking");
            }
            let mut stat: libc::stat = std::mem::zeroed();
            if libc::fstat(fd.as_raw_fd(), &mut stat) != 0 || (stat.st_size as u64) < len as u64 {
                bail!("the worker's memory file is smaller than the page");
            }
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE,
                fd.as_raw_fd(),
                0,
            );
            if ptr == libc::MAP_FAILED {
                bail!("mapping the worker's memory file failed: {}", std::io::Error::last_os_error());
            }
            Ok(Self { ptr: std::ptr::NonNull::new_unchecked(ptr.cast()), len })
        }
    }
}

impl AsMut<[u8]> for MappedPixels {
    fn as_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` maps `len` readable and writable bytes for as long
        // as `self` lives.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for MappedPixels {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the mapping made in `map`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}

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
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).context("reading worker message header length")?;
    let header_len = u32::from_le_bytes(len_buf) as u64;
    if header_len > MAX_MESSAGE_BYTES {
        bail!("worker message header implausibly large ({header_len} bytes)");
    }
    let mut header_buf = vec![0u8; header_len as usize];
    r.read_exact(&mut header_buf).context("reading worker message header")?;
    let header = serde_json::from_slice(&header_buf).context("parsing worker message header")?;

    let mut blob_len_buf = [0u8; 8];
    r.read_exact(&mut blob_len_buf).context("reading worker message blob length")?;
    let blob_len = u64::from_le_bytes(blob_len_buf);
    if blob_len > MAX_MESSAGE_BYTES {
        bail!("worker message blob exceeds the size cap ({blob_len} bytes)");
    }
    let mut blob = vec![0u8; blob_len as usize];
    r.read_exact(&mut blob).context("reading worker message blob")?;
    Ok((header, blob))
}
