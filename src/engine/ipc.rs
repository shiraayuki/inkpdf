//! How the app and its PDF render workers (`engine::pdf_worker`) reach each
//! other, per system: the streams the messages of `worker_protocol` go
//! over, and the shared memory rendered pages come back in, so that a
//! page's pixels reach the app without being copied.
//!
//! Each system's module offers the same: `spawn_worker`, the stream types
//! `ToWorker`/`FromWorker`, `Peer` (what the app keeps of the worker's
//! process), `SharedMemory`, `receive_memory`/`send_memory` (the memory's
//! hand-over, just ahead of the message about it), `paint_into_memory`
//! (the worker's side) and `MappedPixels` (the app's side).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("inkpdf's PDF workers run on Linux and Windows");
