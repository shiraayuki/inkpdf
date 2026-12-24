//! The sandbox the PDF worker subprocesses (see `engine::pdf_worker`) put
//! themselves in before they touch any untrusted PDF bytes. All poppler
//! parsing/rendering happens in one of these workers - never in the main
//! GTK process - so a memory-corruption bug in poppler can't do anything
//! with the app's own privileges: afterwards a worker can't write to any
//! file (one it opened before aside) or start a program. On Linux it can't
//! read the user's files or reach the network either; on Windows it still
//! can. How that is done depends on the system: see `linux` and `windows`.
//!
//! A system that can't apply a layer runs the worker without it rather than
//! refusing to open PDFs at all, but the app then says so.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

/// Applies the system's sandbox to this process, for good. An error says
/// what of it could not be applied; the rest is.
pub fn apply() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return linux::apply();
    #[cfg(windows)]
    return windows::apply();
}

/// Proves the sandbox actually blocks something, rather than just not
/// warning on startup: applies it, then tries a forbidden write, a
/// forbidden exec, reading someone's file, reaching the network and (as a
/// control showing the sandbox isn't *overly* restrictive) reading a file
/// of the system - one line per check on stdout, so a test in the
/// unsandboxed main process can assert on the outcome.
pub fn run_selftest() -> ! {
    let private = std::env::temp_dir().join(format!("inkpdf-sandbox-private-{}", std::process::id()));
    let _ = std::fs::write(&private, b"secret");
    // Whoever runs this clears it away; there is no deleting from in here.
    println!("private file: {}", private.display());
    let listener = std::net::TcpListener::bind("127.0.0.1:0");

    println!("sandbox: {}", apply().err().as_deref().unwrap_or("applied"));

    let say = |what: &str, done: bool| println!("{what}: {}", if done { "allowed" } else { "blocked" });
    say("private", std::fs::read(&private).is_ok());
    if let Ok(address) = listener.and_then(|l| l.local_addr()) {
        say("network", std::net::TcpStream::connect(address).is_ok());
    }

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
        std::fs::read("/usr/lib/os-release").or_else(|_| std::fs::read("/etc/fonts/fonts.conf"))
    };
    println!("read: {}", if read_result.is_ok() { "allowed" } else { "blocked" });

    std::process::exit(0);
}
