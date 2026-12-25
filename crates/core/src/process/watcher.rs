//! macOS and the BSDs don't end a program when the one that started it is
//! gone. A shell watches instead: it waits for a pipe to close, which happens
//! however this process ends, and then ends the group.

use std::{
    io,
    os::unix::process::CommandExt as _,
    process::{self, Stdio},
};

use tokio::process::{Child, Command};

#[cfg_attr(test, allow(dead_code))]
pub fn hide(_: &mut process::Command) {}

/// The program leads a group of its own.
pub struct Group {
    watcher: process::Child,
}

pub fn spawn(command: &mut Command) -> io::Result<(Child, Group)> {
    let child = command.process_group(0).spawn()?;
    let id = child.id().ok_or(io::ErrorKind::NotFound)?;
    let watcher = process::Command::new("/bin/sh")
        // Without `--`, which dash takes for a number.
        .args(["-c", "read -r _; kill -TERM \"-$0\"", &id.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Whoever stops this process with Ctrl+C mustn't stop it first.
        .process_group(0)
        .spawn();
    match watcher {
        Ok(watcher) => Ok((child, Group { watcher })),
        Err(error) => {
            signal(&child, libc::SIGTERM);
            Err(error)
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // Before the pipe closes: the number of the group may be somebody
        // else's by then.
        let _ = self.watcher.kill();
        let _ = self.watcher.wait();
    }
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

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use super::*;

    fn sleeper() -> Command {
        let mut command = Command::new("sleep");
        command.arg("60");
        command
    }

    #[tokio::test]
    async fn ends_the_group_when_we_are_gone() {
        let (mut child, mut group) = spawn(&mut sleeper()).unwrap();
        // As it is if this process is killed.
        drop(group.watcher.stdin.take());
        let ended = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
        assert!(!ended.unwrap().unwrap().success());
    }

    #[tokio::test]
    async fn leaves_the_group_alone_otherwise() {
        for ends in [Group::end, Group::kill] {
            let (mut child, mut group) = spawn(&mut sleeper()).unwrap();
            assert!(child.try_wait().unwrap().is_none());
            ends(&mut group, &child);
            assert!(!child.wait().await.unwrap().success());
        }
        let (mut child, group) = spawn(&mut sleeper()).unwrap();
        drop(group);
        thread::sleep(Duration::from_millis(200));
        assert!(child.try_wait().unwrap().is_none());
        child.kill().await.unwrap();
    }
}
