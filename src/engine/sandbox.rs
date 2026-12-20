//! The sandbox the PDF worker subprocesses (see `engine::pdf_worker`) put
//! themselves in before they touch any untrusted PDF bytes. All poppler
//! parsing/rendering happens in one of these workers - never in the main
//! GTK process - so a memory-corruption bug in poppler can't do anything
//! with the app's own privileges: afterwards a worker can still read, but
//! not write to any file (one it opened before aside) or start a program.
//! How that is done depends on the system: see `linux` and `windows`.
//!
//! Best-effort: a system that can't apply a layer just runs the worker
//! without it rather than refusing to work at all (this is a
//! defense-in-depth layer, not the only thing standing between untrusted
//! input and the rest of the system).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

/// Applies the system's sandbox to this process, for good.
pub fn apply() {
    #[cfg(target_os = "linux")]
    linux::apply();
    #[cfg(windows)]
    windows::apply();
}

/// Proves the sandbox actually blocks something, rather than just not
/// warning on startup: applies it, then tries a forbidden write, a
/// forbidden exec, and (as a control showing the sandbox isn't *overly*
/// restrictive) a plain read - one line per check on stdout, so a test in
/// the unsandboxed main process can assert on the outcome.
pub fn run_selftest() -> ! {
    apply();

    let temp_path = std::env::temp_dir().join(format!("inkpdf-sandbox-selftest-{}", std::process::id()));
    let write_result = std::fs::write(&temp_path, b"x");
    if write_result.is_ok() {
        let _ = std::fs::remove_file(&temp_path);
    }
    println!("write: {}", if write_result.is_ok() { "allowed" } else { "blocked" });

    let exec_result = if cfg!(windows) {
        std::process::Command::new("cmd").args(["/C", "exit"]).status()
    } else {
        std::process::Command::new("/bin/true").status()
    };
    println!("exec: {}", if exec_result.is_ok() { "allowed" } else { "blocked" });

    let read_result = if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        std::fs::read(std::path::Path::new(&windows).join("win.ini"))
            .or_else(|_| std::fs::read(std::path::Path::new(&windows).join("System32\\drivers\\etc\\hosts")))
    } else {
        std::fs::read("/etc/hostname").or_else(|_| std::fs::read("/proc/version"))
    };
    println!("read: {}", if read_result.is_ok() { "allowed" } else { "blocked" });

    std::process::exit(0);
}
