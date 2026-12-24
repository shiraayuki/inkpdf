//! Windows: the worker puts itself into a job that lets it start no further
//! processes and keeps it off the desktop and the clipboard, then lowers
//! itself to low integrity with every privilege off. From then on it can't
//! write to the user's files and folders (or anything else of normal
//! integrity) - only read - and handles it opened before keep what they
//! could do.

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, AllocateAndInitializeSid, FreeSid, GetLengthSid, PSID, SECURITY_MANDATORY_LABEL_AUTHORITY,
    SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::SystemServices::{SE_GROUP_INTEGRITY, SECURITY_MANDATORY_LOW_RID};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::BOOL;

/// Applies both layers; says what is missing if one can't be.
pub fn apply() -> Result<(), String> {
    let job = confine_to_job().map_err(|e| format!("starting programs is not restricted ({e})"));
    let integrity = lower_integrity().map_err(|e| format!("writing files is not restricted ({e})"));
    job.and(integrity)
}

/// A Windows call's outcome as a `Result`.
fn check(ok: BOOL) -> std::io::Result<()> {
    if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// Puts this process into a new job: no more processes than this one, and
/// none of the desktop, display settings, logging off, global atoms, other
/// processes' windows, the clipboard or system settings. The job's handle
/// is left open, so it lasts as long as the process.
fn confine_to_job() -> std::io::Result<()> {
    // SAFETY: plain calls on a job created here, with structs laid out as
    // the calls expect and sized accordingly.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        check(SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast::<c_void>(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                | JOB_OBJECT_UILIMIT_EXITWINDOWS
                | JOB_OBJECT_UILIMIT_GLOBALATOMS
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_READCLIPBOARD
                | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };
        check(SetInformationJobObject(
            job,
            JobObjectBasicUIRestrictions,
            (&raw const ui).cast::<c_void>(),
            size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
        ))?;
        check(AssignProcessToJobObject(job, GetCurrentProcess()))
    }
}

/// Turns off every privilege of this process's token and lowers it to low
/// integrity: no write access to anything of normal integrity afterwards.
/// A process may always lower its own integrity, never raise it again.
fn lower_integrity() -> std::io::Result<()> {
    // SAFETY: the token's handle is owned once opened; the SID is freed
    // after use; the label struct points at it for the one call that reads
    // it, sized with the SID as the call requires.
    unsafe {
        let mut raw: HANDLE = std::ptr::null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut raw))?;
        let token = OwnedHandle::from_raw_handle(raw);
        check(AdjustTokenPrivileges(token.as_raw_handle(), 1, std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut()))?;

        let mut sid: PSID = std::ptr::null_mut();
        check(AllocateAndInitializeSid(
            &SECURITY_MANDATORY_LABEL_AUTHORITY,
            1,
            SECURITY_MANDATORY_LOW_RID as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut sid,
        ))?;
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY as u32 } };
        let lowered = SetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            (&raw const label).cast::<c_void>(),
            (size_of::<TOKEN_MANDATORY_LABEL>() + GetLengthSid(sid) as usize) as u32,
        );
        FreeSid(sid);
        check(lowered)
    }
}
