//! A job object of Windows. It counts the processes in it, and this one may be the only
//! one, so it cannot start a program. Programs of the user that run already could still
//! do that for it.
//!
//! The process makes the job itself, as with the sandboxes of the other systems, and
//! closes the only handle. The job lasts as long as the process, and nobody can change it
//! any more. It does not end together with the manager, on purpose: a machine whose
//! manager is gone saves itself first.
//!
//! A job says nothing about files or the network. For those, Windows has AppContainers.

use crate::{Needs, Protection};
use std::{
    io,
    mem::{size_of, zeroed},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null,
};
use windows_sys::Win32::System::{
    JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS,
        JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES,
        JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
        JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_LIMIT_INFORMATION,
        JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECTINFOCLASS, JobObjectBasicLimitInformation,
        JobObjectBasicUIRestrictions, SetInformationJobObject,
    },
    Threading::GetCurrentProcess,
};

const REASON: &str = "on Windows, it only cannot start programs; it can still reach your files";

pub fn enter(needs: &Needs) -> Protection {
    match enter_job(needs) {
        Ok(()) => Protection::Part(REASON.into()),
        Err(error) => Protection::None(format!("Windows gives it no job: {error}")),
    }
}

/// What it may do on the desktop: no logging out, no other resolution or settings, no
/// clipboard, no messages to windows of others. None of this is promised to anybody.
fn limits_of_desktop(needs: &Needs) -> u32 {
    let always = JOB_OBJECT_UILIMIT_DESKTOP
        | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
        | JOB_OBJECT_UILIMIT_EXITWINDOWS
        | JOB_OBJECT_UILIMIT_READCLIPBOARD
        | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD;
    if needs.graphics {
        // Drivers of graphics cards are in this process, and may look at windows.
        return always;
    }
    always | JOB_OBJECT_UILIMIT_GLOBALATOMS | JOB_OBJECT_UILIMIT_HANDLES
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set<T>(job: &OwnedHandle, class: JOBOBJECTINFOCLASS, value: &T) -> io::Result<()> {
    let (value, size) = ((&raw const *value).cast(), size_of::<T>() as u32);
    // SAFETY: the job is open, and Windows only reads `value`, of which it gets the size.
    check(unsafe { SetInformationJobObject(job.as_raw_handle(), class, value, size) })
}

fn enter_job(needs: &Needs) -> io::Result<()> {
    // Whoever started vBlub can have put it into a job already. Windows then takes a
    // second one only without limits for the desktop.
    enter_new(limits_of_desktop(needs)).or_else(|_| enter_new(0))
}

fn enter_new(limits_of_desktop: u32) -> io::Result<()> {
    // SAFETY: without a name, nobody else can open it, and no process inherits it.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    check((!job.is_null()).into())?;
    // SAFETY: it is open and belongs to nobody else.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    // SAFETY: a structure of numbers, for which zeros are valid.
    let mut limits: JOBOBJECT_BASIC_LIMIT_INFORMATION = unsafe { zeroed() };
    limits.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    limits.ActiveProcessLimit = 1;
    set(&job, JobObjectBasicLimitInformation, &limits)?;
    if limits_of_desktop != 0 {
        let desktop = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: limits_of_desktop,
        };
        set(&job, JobObjectBasicUIRestrictions, &desktop)?;
    }
    // SAFETY: both are open; that of the process always is.
    check(unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) })
}
