//! Linux: Landlock (the file system read-only, nothing executable) and a
//! seccomp filter (no starting programs, no poking at other processes or
//! the kernel).

use landlock::{
    Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
    RulesetCreatedAttr, ABI,
};

/// Applies both layers.
pub fn apply() {
    apply_landlock();
    apply_seccomp();
}

/// Read-only filesystem access everywhere (fonts, shared libs, the config
/// dir, etc. all still need to be readable), no execute, no writing - files
/// opened before stay as they were. Landlock rules can only ever get *more*
/// restrictive within a process, never lifted - exactly right for a worker
/// that does one job and exits, wrong for the long-lived main process,
/// which is why this only ever runs in a worker.
fn apply_landlock() {
    let abi = ABI::V5;
    let build = || -> anyhow::Result<()> {
        Ruleset::default()
            .set_compatibility(CompatLevel::BestEffort)
            .handle_access(AccessFs::from_all(abi))?
            .create()?
            .add_rule(PathBeneath::new(
                PathFd::new("/")?,
                AccessFs::ReadFile | AccessFs::ReadDir,
            ))?
            .restrict_self()?;
        Ok(())
    };
    if let Err(e) = build() {
        eprintln!("[pdf worker] landlock sandbox not applied, continuing unsandboxed: {e}");
    }
}

/// Blocks a small, deliberately conservative set of syscalls that a PDF
/// renderer has zero legitimate use for and that GTK/GLib/Cairo internals
/// never call either (unlike e.g. `clone`/`socket`, which threading and
/// Wayland/D-Bus plumbing may need - those are left alone so a mistake here
/// can't silently break rendering). This specifically closes off the most
/// common post-exploitation moves: spawning a process, ptrace-based
/// injection, and kernel/module tampering.
fn apply_seccomp() {
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};
    use std::collections::BTreeMap;
    use std::convert::TryInto;

    let blocked: &[i64] = &[
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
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
    let rules: BTreeMap<i64, Vec<seccompiler::SeccompRule>> = blocked.iter().map(|&nr| (nr, vec![])).collect();

    let build = || -> anyhow::Result<BpfProgram> {
        let arch = std::env::consts::ARCH.try_into().map_err(|e| anyhow::anyhow!("{e}"))?;
        let filter = SeccompFilter::new(rules, SeccompAction::Allow, SeccompAction::Errno(libc::EPERM as u32), arch)?;
        filter.try_into().map_err(|e: seccompiler::BackendError| anyhow::anyhow!("{e}"))
    };
    match build() {
        Ok(program) => {
            if let Err(e) = seccompiler::apply_filter(&program) {
                eprintln!("[pdf worker] seccomp filter not applied, continuing without it: {e}");
            }
        }
        Err(e) => eprintln!("[pdf worker] could not build seccomp filter, continuing without it: {e:#}"),
    }
}
