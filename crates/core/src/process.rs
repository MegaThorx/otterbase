//! Other programs that this one starts, and that must never outlive it.

use std::{
    io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use async_channel::Sender;
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncRead, BufReader},
    process::{Child, Command},
    sync::watch,
};

/// Sockets have short names, so not every place will do.
pub fn private_folder() -> io::Result<TempDir> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let places = runtime.into_iter().chain([std::env::temp_dir()]);
    let mut builder = tempfile::Builder::new();
    builder
        .prefix("otterbase-")
        .permissions(std::fs::Permissions::from_mode(0o700));
    for place in places {
        if place.as_os_str().len() < 60
            && let Ok(folder) = builder.tempdir_in(&place)
        {
            return Ok(folder);
        }
    }
    builder.tempdir_in(Path::new("/tmp"))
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

/// Ends the program even if this process is killed.
pub fn die_with_us(command: &mut Command) {
    #[cfg(target_os = "linux")]
    // SAFETY: `prctl` with this option only sets a flag of the calling
    // process, and may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

/// A process that leads a group of its own, which ends with it.
pub struct Group(pub Child);

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGTERM);
    }
}

impl Group {
    fn signal(&self, signal: i32) {
        // Without an id it has ended and been waited for, and the number may
        // belong to someone else by now.
        if let Some(id) = self.0.id().and_then(|id| i32::try_from(id).ok()) {
            // SAFETY: sends a signal to processes we started, nothing more.
            unsafe { libc::kill(-id, signal) };
        }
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
    command
        .stdin(input)
        .stdout(output)
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    die_with_us(&mut command);
    let mut child = Group(command.spawn()?);
    // With our ends of its pipes, or nobody would see that they are closed.
    drop(command);
    let out = child.0.stdout.take();
    let error = child.0.stderr.take();
    let work = async {
        tokio::join!(
            lines(out, |line| said.try_send(Said::Out(line)).is_ok()),
            lines(error, |line| said.try_send(Said::Error(line)).is_ok()),
        );
        child.0.wait().await
    };
    tokio::select! {
        status = work => return status,
        _ = stop.wait_for(|stop| *stop) => {}
    }
    child.signal(libc::SIGTERM);
    if let Ok(status) = tokio::time::timeout(PATIENCE, child.0.wait()).await {
        return status;
    }
    child.signal(libc::SIGKILL);
    child.0.wait().await
}

async fn lines(from: Option<impl AsyncRead + Unpin>, to: impl Fn(String) -> bool) {
    let Some(from) = from else { return };
    let mut lines = BufReader::new(from).split(b'\n');
    while let Ok(Some(line)) = lines.next_segment().await {
        to(String::from_utf8_lossy(&line).trim_end().to_owned());
    }
}
