//! Linux: a Unix socket pair as the worker's stdin and stdout, and pages in
//! sealed memory files (`memfd`) passed over it as descriptors.

use std::io::{BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, bail};
use gtk::cairo;

/// The app's end of the stream to a worker.
pub type ToWorker = UnixStream;
/// The app's end of the stream from a worker.
pub type FromWorker = UnixStream;

/// What the app needs of a worker's process to take memory from it:
/// nothing on Linux, where the memory comes with the message.
pub struct Peer;

/// A worker's rendered page: a memory file, sealed against shrinking.
pub struct SharedMemory(OwnedFd);

/// Starts `exe` with `arg` as a worker, with a Unix socket as its stdin and
/// stdout rather than two pipes: it can pass the memory files rendered pages
/// come in.
pub fn spawn_worker(exe: &std::path::Path, arg: &str) -> Result<(Child, Peer, ToWorker, FromWorker)> {
    let (ours, theirs) = UnixStream::pair().context("making the worker's socket")?;
    let child = Command::new(exe)
        .arg(arg)
        .stdin(Stdio::from(OwnedFd::from(theirs.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(theirs)))
        .stderr(Stdio::inherit())
        .spawn()
        .context("spawning sandboxed PDF render worker")?;
    Ok((child, Peer, ours.try_clone()?, ours))
}

/// Receives the memory a page may come in, sent with `send_memory` just
/// before the page's message.
pub fn receive_memory(from: &mut BufReader<FromWorker>, _peer: &Peer) -> Result<Option<SharedMemory>> {
    // Read straight off the socket: nothing may sit read ahead in the
    // buffer, or the descriptor would be paired with the wrong byte.
    if !from.buffer().is_empty() {
        bail!("the worker sent more than it was asked for");
    }
    Ok(recv_fd(from.get_ref().as_raw_fd())?.map(SharedMemory))
}

/// Worker side: sends `memory` (or word that there is none) to the app,
/// ahead of the message about it. `out` is the worker's stdout.
pub fn send_memory(out: &mut impl Write, memory: Option<SharedMemory>) -> std::io::Result<()> {
    out.flush()?;
    send_fd(std::io::stdout().as_raw_fd(), memory.as_ref().map(|m| &m.0))
}

/// Worker side: a fresh memory file of `stride * height` bytes holding a
/// `width x height` ARGB32 surface that `paint` painted, sealed - it can no
/// longer be written, grown or shrunk.
pub fn paint_into_memory(
    width: i32,
    height: i32,
    stride: i32,
    paint: impl FnOnce(&cairo::ImageSurface) -> Result<()>,
) -> Result<SharedMemory> {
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
                let painted = paint(&surface);
                surface.finish();
                painted
            });
        libc::munmap(map, len);
        painted?;
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
        if libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) != 0 {
            bail!("sealing: {}", std::io::Error::last_os_error());
        }
        Ok(SharedMemory(file))
    }
}

/// Sends one byte over the Unix socket `socket`, with `fd` passed along if
/// given - the receiver gets its own descriptor for the same file.
fn send_fd(socket: RawFd, fd: Option<&OwnedFd>) -> std::io::Result<()> {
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
fn recv_fd(socket: RawFd) -> Result<Option<OwnedFd>> {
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
    /// Maps the first `len` bytes of `memory`. Refused unless the file is
    /// sealed against shrinking and at least `len` long - a file that could
    /// shrink under the mapping would crash this process on the next read.
    pub fn map(memory: &SharedMemory, len: usize) -> Result<Self> {
        let fd = &memory.0;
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
            let ptr = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE, fd.as_raw_fd(), 0);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_memory_file_sealed_against_shrinking_and_big_enough_is_mapped() {
        let file = |len: i64, seals: i32| unsafe {
            let fd = OwnedFd::from_raw_fd(libc::memfd_create(c"test".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING));
            assert_eq!(libc::ftruncate(fd.as_raw_fd(), len), 0);
            if seals != 0 {
                assert_eq!(libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals), 0);
            }
            SharedMemory(fd)
        };
        assert!(MappedPixels::map(&file(4096, 0), 4096).is_err(), "could shrink");
        assert!(MappedPixels::map(&file(1024, libc::F_SEAL_SHRINK), 4096).is_err(), "too small");
        assert!(MappedPixels::map(&file(4096, libc::F_SEAL_SHRINK), 0).is_err());
        let mut pixels = MappedPixels::map(&file(4096, libc::F_SEAL_SHRINK | libc::F_SEAL_WRITE), 4096).unwrap();
        pixels.as_mut()[4095] = 7;
        assert_eq!(pixels.as_mut().len(), 4096);
    }
}
