//! Linux: Landlock (of the file system only fonts, libraries and system
//! data, and only to read; nothing executable, no network, no signals to
//! others) and a seccomp filter (no starting programs, no sockets, no
//! poking at other processes or the kernel).

use std::ffi::{CStr, OsStr, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use landlock::{
    ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
    Scope, path_beneath_rules,
};

/// Applies both layers; says what is missing if one can't be.
pub fn apply() -> Result<(), String> {
    // Has to look around before the doors close.
    let readable = readable_paths();
    let files = apply_landlock(&readable).map_err(|e| format!("access to files is not restricted ({e:#})"));
    let calls = apply_seccomp().map_err(|e| format!("system calls are not restricted ({e:#})"));
    match (files, calls) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
        (Err(a), Err(b)) => Err(format!("{a}; {b}")),
    }
}

/// What rendering a PDF needs to read: the system's libraries and data
/// (poppler's character maps, time zones), and the fonts for those a PDF
/// doesn't bring along, wherever fontconfig is set up to look for them.
/// Not the home folder, nor other processes' /proc.
fn readable_paths() -> Vec<PathBuf> {
    let system = [
        "/usr", "/lib", "/lib32", "/lib64", "/app", "/nix/store", "/gnu/store", "/run/host/fonts", "/run/host/fonts-cache",
        "/run/host/user-fonts", "/run/host/user-fonts-cache", "/run/host/local-fonts", "/etc/fonts", "/etc/ld.so.cache",
        "/etc/ld.so.conf", "/etc/ld.so.conf.d", "/etc/localtime", "/etc/papersize", "/dev/null", "/dev/zero", "/dev/urandom",
        "/sys/devices/system/cpu",
    ];
    let mut paths: Vec<PathBuf> = system.iter().map(PathBuf::from).collect();
    paths.extend(font_paths());
    paths
}

#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcInit() -> c_int;
    fn FcConfigGetFontDirs(config: *mut c_void) -> *mut c_void;
    fn FcConfigGetCacheDirs(config: *mut c_void) -> *mut c_void;
    fn FcConfigGetConfigFiles(config: *mut c_void) -> *mut c_void;
    fn FcStrListNext(list: *mut c_void) -> *mut c_char;
    fn FcStrListDone(list: *mut c_void);
}

/// The folders fontconfig looks for fonts in, its caches and its
/// configuration, which it reads here once for the whole process.
fn font_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    // SAFETY: fontconfig's own calls on its current configuration (null);
    // the strings a list hands out are valid until it is done.
    unsafe {
        if FcInit() == 0 {
            return paths;
        }
        for list in [FcConfigGetFontDirs, FcConfigGetCacheDirs, FcConfigGetConfigFiles] {
            let list = list(std::ptr::null_mut());
            if list.is_null() {
                continue;
            }
            loop {
                let path = FcStrListNext(list);
                if path.is_null() {
                    break;
                }
                paths.push(PathBuf::from(OsStr::from_bytes(CStr::from_ptr(path).to_bytes())));
            }
            FcStrListDone(list);
        }
    }
    paths
}

/// Read-only access to `readable`, none to any other file, no execute, no
/// writing, no TCP, and no signals or abstract sockets out of the process,
/// as far as the kernel knows these - files opened before stay as they
/// were. Landlock rules can only ever get *more* restrictive within a
/// process, never lifted - exactly right for a worker that does one job and
/// exits, wrong for the long-lived main process, which is why this only
/// ever runs in a worker.
fn apply_landlock(readable: &[PathBuf]) -> anyhow::Result<()> {
    let read = AccessFs::ReadFile | AccessFs::ReadDir;
    let applied = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(ABI::V5))?
        .handle_access(AccessNet::from_all(ABI::V4))?
        .scope(Scope::from_all(ABI::V6))?
        .create()?
        // Leaves out what isn't there.
        .add_rules(path_beneath_rules(readable, read))?
        .restrict_self()?;
    anyhow::ensure!(applied.ruleset != RulesetStatus::NotEnforced, "this kernel has no Landlock");
    Ok(())
}

/// Blocks syscalls a PDF renderer has no use for: starting a program,
/// reaching the network or another program's socket, getting at other
/// processes, and those that change the system or have a history of holes in
/// the kernel. What isn't listed is allowed, so that no library is broken
/// by an update of itself.
fn apply_seccomp() -> anyhow::Result<()> {
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule,
    };
    use std::collections::BTreeMap;

    let blocked: &[i64] = &[
        libc::SYS_execve,
        libc::SYS_execveat,
        // Network and local sockets; the one to the app is there already.
        libc::SYS_socket,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept,
        libc::SYS_accept4,
        // Does other calls out of sight of this filter.
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
        // Other processes.
        libc::SYS_kill,
        libc::SYS_tkill,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_open,
        libc::SYS_pidfd_getfd,
        libc::SYS_pidfd_send_signal,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
        // The system.
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_open_by_handle_at,
        libc::SYS_chroot,
        libc::SYS_kexec_load,
        libc::SYS_reboot,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_swapon,
        libc::SYS_swapoff,
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
    ];
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = blocked.iter().map(|&nr| (nr, vec![])).collect();
    // A process ends itself with this one (abort): to others only.
    let others = SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, u64::from(std::process::id()))?;
    rules.insert(libc::SYS_tgkill, vec![SeccompRule::new(vec![others])?]);

    let arch = std::env::consts::ARCH.try_into().map_err(|e| anyhow::anyhow!("{e}"))?;
    let filter = SeccompFilter::new(rules, SeccompAction::Allow, SeccompAction::Errno(libc::EPERM as u32), arch)?;
    let program: BpfProgram = filter.try_into()?;
    seccompiler::apply_filter(&program)?;
    Ok(())
}
