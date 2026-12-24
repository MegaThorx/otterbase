//! Other programs that this one starts, and that must never outlive it.

use std::{
    io,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use async_channel::Sender;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncRead, BufReader},
    process::{Child, Command},
    sync::watch,
};

#[cfg_attr(target_os = "linux", path = "process/linux.rs")]
#[cfg_attr(all(unix, not(target_os = "linux")), path = "process/watcher.rs")]
#[cfg_attr(windows, path = "process/windows.rs")]
mod system;

/// What other systems use, so that it is tested here too.
#[cfg(all(test, target_os = "linux"))]
#[path = "process/watcher.rs"]
mod watcher;

/// Where a program is in a folder. On Windows its file has an extension.
pub fn program_in(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// What a program says to these arguments, if it ends well.
pub fn answer(program: &Path, arguments: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new(program);
    command.args(arguments).stdin(Stdio::null());
    system::hide(&mut command);
    let output = command.output().ok()?;
    let is_ok = output.status.success();
    is_ok.then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The first command that `choose` has for this system or one of those it is
/// made from. They go by their short names, such as `debian`.
pub fn for_this_system(choose: impl Fn(&str) -> Option<&'static str>) -> Option<String> {
    for_system(&std::fs::read_to_string("/etc/os-release").ok()?, choose)
}

pub fn for_system(release: &str, choose: impl Fn(&str) -> Option<&'static str>) -> Option<String> {
    let value = |name: &str| {
        let line = release.lines().find_map(|line| line.strip_prefix(name))?;
        Some(line.trim_matches('"').to_owned())
    };
    let ids = [value("ID="), value("ID_LIKE=")];
    let mut ids = ids.iter().flatten().flat_map(|ids| ids.split_whitespace());
    ids.find_map(choose).map(str::to_owned)
}

/// The folders in one of these parents whose names start this way, for programs
/// that keep their versions side by side. `inner` is where in there they are.
pub fn versions_in(parent: &Path, start: &str, inner: &str) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
    let mut found: Vec<_> = entries
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(start))
        .map(|entry| entry.path().join(inner))
        .filter(|folder| folder.is_dir())
        .collect();
    found.sort();
    found
}

/// Where Windows keeps the programs that somebody installed.
pub fn program_files() -> Vec<PathBuf> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let places = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"].map(std::env::var_os);
    let mut places: Vec<PathBuf> = places.into_iter().flatten().map(Into::into).collect();
    places.dedup();
    places
}

/// A program with everything that it starts. All of it ends when this is
/// dropped, and also if this process is killed.
pub struct Group {
    pub child: Child,
    system: system::Group,
}

impl Drop for Group {
    fn drop(&mut self) {
        self.system.end(&self.child);
    }
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.kill_on_drop(true);
        let (child, system) = system::spawn(command)?;
        Ok(Self { child, system })
    }

    /// Lets the program end by itself, for a while.
    async fn stop(&mut self) -> io::Result<ExitStatus> {
        self.system.end(&self.child);
        if let Ok(status) = tokio::time::timeout(PATIENCE, self.child.wait()).await {
            return status;
        }
        self.system.kill(&self.child);
        self.child.wait().await
    }
}

/// How long a program gets to end by itself.
const PATIENCE: Duration = Duration::from_secs(3);

/// What a program wrote, line by line.
#[derive(Debug, PartialEq, Eq)]
pub enum Said {
    Out(String),
    Error(String),
}

/// Runs a program to its end, or until `stop` turns true or closes. Returns
/// only when it is gone.
pub async fn run(
    command: Command,
    said: Sender<Said>,
    stop: watch::Receiver<bool>,
) -> io::Result<ExitStatus> {
    run_between(command, Stdio::null(), Stdio::piped(), said, stop).await
}

/// The same with something to read, and somewhere else to write to. Its errors
/// still go to `said`.
pub async fn run_between(
    mut command: Command,
    input: Stdio,
    output: Stdio,
    said: Sender<Said>,
    mut stop: watch::Receiver<bool>,
) -> io::Result<ExitStatus> {
    command.stdin(input).stdout(output).stderr(Stdio::piped());
    let mut group = Group::spawn(&mut command)?;
    // With our ends of its pipes, or nobody would see that they are closed.
    drop(command);
    let out = group.child.stdout.take();
    let error = group.child.stderr.take();
    let work = async {
        tokio::join!(
            lines(out, |line| said.try_send(Said::Out(line)).is_ok()),
            lines(error, |line| said.try_send(Said::Error(line)).is_ok()),
        );
        group.child.wait().await
    };
    tokio::select! {
        status = work => return status,
        _ = stop.wait_for(|stop| *stop) => {}
    }
    group.stop().await
}

async fn lines(from: Option<impl AsyncRead + Unpin>, to: impl Fn(String) -> bool) {
    let Some(from) = from else { return };
    let mut lines = BufReader::new(from).split(b'\n');
    while let Ok(Some(line)) = lines.next_segment().await {
        to(String::from_utf8_lossy(&line).trim_end().to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that goes on for longer than any test.
    fn sleeper() -> Command {
        #[cfg(unix)]
        let mut command = Command::new("sh");
        #[cfg(unix)]
        command.args(["-c", "sleep 60 & echo $!; wait"]);
        #[cfg(windows)]
        let mut command = Command::new("cmd");
        #[cfg(windows)]
        command.args(["/c", "echo started & ping -n 60 127.0.0.1"]);
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        command
    }

    #[tokio::test]
    async fn everything_ends_with_the_group() {
        let mut group = Group::spawn(&mut sleeper()).unwrap();
        let mut out = BufReader::new(group.child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).await.unwrap();
        assert!(!line.trim().is_empty());
        drop(group);
        // The pipe closes once the last one that holds it is gone.
        let rest = async { while out.read_line(&mut line).await.unwrap() > 0 {} };
        tokio::time::timeout(Duration::from_secs(10), rest)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn stops_when_asked() {
        let (said, lines) = async_channel::unbounded();
        let (stop, stopped) = watch::channel(false);
        let running = tokio::spawn(run(sleeper(), said, stopped));
        lines.recv().await.unwrap();
        stop.send_replace(true);
        let status = tokio::time::timeout(Duration::from_secs(10), running).await;
        assert!(!status.unwrap().unwrap().unwrap().success());
    }
}
