//! Windows: pipes as the worker's stdin and stdout, and pages in shared
//! memory - a section backed by the paging file - whose handle the app
//! takes over from the worker's process.
//!
//! The handle goes one way only: the worker names it, the app duplicates it
//! out of the worker (with the process handle it got when starting it) and
//! closes it there. The worker never gets a handle to the app's process,
//! which would let it take the app's handles in turn.

use std::io::{BufReader, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{Context, Result, bail};
use gtk::cairo;
use windows_sys::Win32::Foundation::{DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, FILE_MAP_COPY, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The app's end of the stream to a worker.
pub type ToWorker = ChildStdin;
/// The app's end of the stream from a worker.
pub type FromWorker = ChildStdout;

/// The worker's process, to take the memory it rendered into out of it.
pub struct Peer(OwnedHandle);

/// A worker's rendered page: a section of shared memory.
pub struct SharedMemory(OwnedHandle);

/// Starts `exe` with `arg` as a worker, its stdin and stdout piped.
pub fn spawn_worker(exe: &std::path::Path, arg: &str) -> Result<(Child, Peer, ToWorker, FromWorker)> {
    let mut child = Command::new(exe)
        .arg(arg)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("spawning sandboxed PDF render worker")?;
    let to = child.stdin.take().context("the worker's stdin")?;
    let from = child.stdout.take().context("the worker's stdout")?;
    let peer = Peer(child.as_handle().try_clone_to_owned().context("keeping the worker's process handle")?);
    Ok((child, peer, to, from))
}

/// Receives the memory a page may come in, sent with `send_memory` just
/// before the page's message: a byte saying whether there is any, then the
/// handle's value in the worker, which is duplicated into this process.
pub fn receive_memory(from: &mut BufReader<FromWorker>, peer: &Peer) -> Result<Option<SharedMemory>> {
    let mut flag = [0u8; 1];
    from.read_exact(&mut flag).context("the worker hung up")?;
    match flag[0] {
        0 => Ok(None),
        1 => {
            let mut value = [0u8; 8];
            from.read_exact(&mut value).context("the worker hung up")?;
            let theirs = u64::from_le_bytes(value) as usize as HANDLE;
            let mut ours: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicates a handle out of the worker's process, whose
            // handle `peer` owns; whatever the worker named, the result is a
            // handle of this process that `OwnedHandle` then owns. Closing
            // the source leaves the worker without it.
            let ok = unsafe {
                DuplicateHandle(
                    peer.0.as_raw_handle(),
                    theirs,
                    GetCurrentProcess(),
                    &mut ours,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
                )
            };
            if ok == 0 {
                bail!("taking over the worker's memory: {}", std::io::Error::last_os_error());
            }
            // SAFETY: `ours` was just made for this process and is owned by
            // nothing else.
            Ok(Some(SharedMemory(unsafe { OwnedHandle::from_raw_handle(ours) })))
        }
        other => bail!("the worker sent {other} where it should say whether memory follows"),
    }
}

/// Worker side: sends `memory` (or word that there is none) to the app,
/// ahead of the message about it. The handle is left open here: the app
/// closes it when it takes it over.
pub fn send_memory(out: &mut impl Write, memory: Option<SharedMemory>) -> std::io::Result<()> {
    match memory {
        None => out.write_all(&[0]),
        Some(memory) => {
            let raw = memory.0.into_raw_handle();
            out.write_all(&[1])?;
            out.write_all(&(raw as usize as u64).to_le_bytes())
        }
    }
}

/// Worker side: fresh shared memory of `stride * height` bytes holding a
/// `width x height` ARGB32 surface that `paint` painted.
pub fn paint_into_memory(
    width: i32,
    height: i32,
    stride: i32,
    paint: impl FnOnce(&cairo::ImageSurface) -> Result<()>,
) -> Result<SharedMemory> {
    if width <= 0 || height <= 0 {
        bail!("nothing to render");
    }
    let len = stride as usize * height as usize;
    // SAFETY: a section and a view of it, both checked for failure; the
    // surface over the view is finished before the view is unmapped, and
    // the section's handle is owned from the start.
    unsafe {
        let raw = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            (len as u64 >> 32) as u32,
            len as u32,
            std::ptr::null(),
        );
        if raw.is_null() {
            bail!("CreateFileMappingW: {}", std::io::Error::last_os_error());
        }
        let section = OwnedHandle::from_raw_handle(raw);
        let view = MapViewOfFile(section.as_raw_handle(), FILE_MAP_ALL_ACCESS, 0, 0, len);
        if view.Value.is_null() {
            bail!("MapViewOfFile: {}", std::io::Error::last_os_error());
        }
        let painted = cairo::ImageSurface::create_for_data_unsafe(view.Value.cast(), cairo::Format::ARgb32, width, height, stride)
            .map_err(anyhow::Error::from)
            .and_then(|surface| {
                let painted = paint(&surface);
                surface.finish();
                painted
            });
        UnmapViewOfFile(view);
        painted?;
        Ok(SharedMemory(section))
    }
}

/// Pixels the PDF worker rendered into shared memory, mapped into this
/// process copy-on-write: drawing on them changes nothing for the worker.
pub struct MappedPixels {
    ptr: std::ptr::NonNull<u8>,
    len: usize,
}

// SAFETY: the view belongs to this value alone; nothing else reads or
// writes it through another pointer.
unsafe impl Send for MappedPixels {}

impl MappedPixels {
    /// Maps the first `len` bytes of `memory`. Refused unless the whole
    /// `len` is there - a section can't shrink afterwards.
    pub fn map(memory: &SharedMemory, len: usize) -> Result<Self> {
        if len == 0 {
            bail!("nothing to map");
        }
        // SAFETY: a view of a section we own a handle to, checked for
        // failure and for its size, and only kept as long as `Self`.
        unsafe {
            let view = MapViewOfFile(memory.0.as_raw_handle(), FILE_MAP_COPY, 0, 0, len);
            if view.Value.is_null() {
                bail!("mapping the worker's memory failed: {}", std::io::Error::last_os_error());
            }
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            let known = VirtualQuery(view.Value, &mut info, size_of::<MEMORY_BASIC_INFORMATION>());
            if known == 0 || info.RegionSize < len {
                UnmapViewOfFile(view);
                bail!("the worker's memory is smaller than the page");
            }
            Ok(Self { ptr: std::ptr::NonNull::new_unchecked(view.Value.cast()), len })
        }
    }
}

impl AsMut<[u8]> for MappedPixels {
    fn as_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` is a view of at least `len` readable and writable
        // (copy-on-write) bytes for as long as `self` lives.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for MappedPixels {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the view made in `map`.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr.as_ptr().cast() });
        }
    }
}
