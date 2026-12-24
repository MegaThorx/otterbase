//! Linux ends a program by itself when the one that started it is gone.

use std::io;

use tokio::process::{Child, Command};

pub fn hide(_: &mut std::process::Command) {}

/// The program leads a group of its own.
pub struct Group;

pub fn spawn(command: &mut Command) -> io::Result<(Child, Group)> {
    command.process_group(0);
    // SAFETY: `prctl` with this option only sets a flag of the calling
    // process, and may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    Ok((command.spawn()?, Group))
}

impl Group {
    pub fn end(&mut self, child: &Child) {
        signal(child, libc::SIGTERM);
    }

    pub fn kill(&mut self, child: &Child) {
        signal(child, libc::SIGKILL);
    }
}

fn signal(child: &Child, signal: i32) {
    // Without an id it has ended and been waited for, and the number may
    // belong to someone else by now.
    if let Some(id) = child.id().and_then(|id| i32::try_from(id).ok()) {
        // SAFETY: sends a signal to processes we started, nothing more.
        unsafe { libc::kill(-id, signal) };
    }
}
