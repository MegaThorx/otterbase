//! Windows puts a program into a job together with everything that it starts.
//! The job ends all of them when its last handle closes, which happens however
//! this process ends.

use std::{
    io,
    mem::{size_of, zeroed},
    os::windows::{
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
        process::CommandExt as _,
    },
    ptr::null,
};

use tokio::process::{Child, Command};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        },
    },
};

/// Without this, each program would open a black window.
pub fn hide(command: &mut std::process::Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

pub struct Group {
    job: OwnedHandle,
}

pub fn spawn(command: &mut Command) -> io::Result<(Child, Group)> {
    let group = Group { job: new_job()? };
    // It doesn't run before it is in the job, or it could start something
    // that isn't.
    command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    let child = command.spawn()?;
    let (Some(id), Some(process)) = (child.id(), child.raw_handle()) else {
        return Err(io::ErrorKind::NotFound.into());
    };
    // SAFETY: both handles are open, as `group` and `child` own them.
    let assigned = unsafe { AssignProcessToJobObject(group.handle(), process as HANDLE) };
    // On an error, `kill_on_drop` ends what never ran.
    check(assigned)?;
    resume(id)?;
    Ok((child, group))
}

impl Group {
    fn handle(&self) -> HANDLE {
        self.job.as_raw_handle() as HANDLE
    }

    /// There is no polite way to ask a program without a window.
    pub fn end(&mut self, _: &Child) {
        // SAFETY: the job is ours, and holds only what we started.
        unsafe { TerminateJobObject(self.handle(), 1) };
    }

    pub fn kill(&mut self, child: &Child) {
        self.end(child);
    }
}

fn check(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn new_job() -> io::Result<OwnedHandle> {
    // SAFETY: the pointers are allowed to be null, and the structure is plain
    // data of the size that is given.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job as _);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        check(SetInformationJobObject(
            job.as_raw_handle() as HANDLE,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;
        Ok(job)
    }
}

/// Lets a process run that was started suspended. The standard library doesn't
/// hand out its thread, so it has to be looked for.
fn resume(process: u32) -> io::Result<()> {
    // SAFETY: the structure tells its size, and every handle is closed by its
    // owner.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(snapshot as _);
        let all = snapshot.as_raw_handle() as HANDLE;
        let mut entry: THREADENTRY32 = zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut is_there = Thread32First(all, &mut entry);
        while is_there != 0 {
            if entry.th32OwnerProcessID == process {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if thread.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let thread = OwnedHandle::from_raw_handle(thread as _);
                return match ResumeThread(thread.as_raw_handle() as HANDLE) {
                    u32::MAX => Err(io::Error::last_os_error()),
                    _ => Ok(()),
                };
            }
            is_there = Thread32Next(all, &mut entry);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}
