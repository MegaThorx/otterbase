use std::{
    io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    net::UnixStream,
    process::{Child, Command},
    sync::{mpsc, watch},
    task::AbortHandle,
};

use super::{super::askpass, messages};
use crate::{
    Access, ConnectError,
    transport::{BoxIo, Endpoint, Target, Transport},
};

/// Lines of `ssh` that are kept for messages.
const MAX_LINES: usize = 60;
/// How often to look whether the tunnel is there.
const LOOK_EVERY: Duration = Duration::from_millis(20);
/// How long news from `ssh` may take to get here.
const SETTLE: Duration = Duration::from_millis(50);

/// Starts the tunnel when it is first needed, and again if it broke.
#[derive(Debug)]
pub struct Ssh {
    arguments: Vec<String>,
    host: String,
    targets: Vec<Target>,
    /// Where each target is, as `ssh` wants to have it.
    forwards: Vec<String>,
    limit: Option<Duration>,
    access: Arc<Access>,
    stop: watch::Sender<bool>,
    /// Held while the tunnel is set up, so that there is only ever one.
    tunnel: tokio::sync::Mutex<Option<Tunnel>>,
}

/// A running `ssh`. Dropping it ends the process and everything it started.
#[derive(Debug)]
struct Tunnel {
    /// Holds the sockets. Only the user can look inside.
    folder: TempDir,
    said: Arc<Mutex<Said>>,
    ended: watch::Receiver<bool>,
    supervisor: AbortHandle,
}

#[derive(Debug, Default)]
struct Said {
    lines: Vec<String>,
    channel_problem: Option<String>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.supervisor.abort();
    }
}

impl Tunnel {
    fn is_up(&self) -> bool {
        !*self.ended.borrow()
    }

    fn said(&self) -> MutexGuard<'_, Said> {
        self.said.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn socket(&self, ix: usize) -> PathBuf {
        self.folder.path().join(ix.to_string())
    }
}

impl Ssh {
    pub fn new(
        arguments: Vec<String>,
        host: String,
        targets: Vec<Target>,
        forwards: Vec<String>,
        limit: Option<Duration>,
        access: Arc<Access>,
        stop: watch::Sender<bool>,
    ) -> Self {
        Self {
            arguments,
            host,
            targets,
            forwards,
            limit,
            access,
            stop,
            tunnel: tokio::sync::Mutex::default(),
        }
    }

    async fn start(&self) -> Result<Tunnel, ConnectError> {
        let failed = |error: io::Error| {
            ConnectError::unreachable(match error.kind() {
                io::ErrorKind::NotFound => "The program “ssh” isn't installed.".to_owned(),
                _ => format!("The SSH tunnel can't be started: {error}."),
            })
        };
        let folder = private_folder().map_err(failed)?;
        let mut command = Command::new("ssh");
        command.args(&self.arguments);
        for (ix, forward) in self.forwards.iter().enumerate() {
            let socket = folder.path().join(ix.to_string());
            command
                .arg("-L")
                .arg(format!("{}:{forward}", socket.display()));
        }
        // After `--` a host can't be mistaken for an option.
        command.arg("--").arg(&self.host);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // So that what `ssh` starts, such as jump hosts, ends with it.
            .process_group(0)
            .kill_on_drop(true);
        die_with_us(&mut command);
        let listener = askpass::listen(&mut command, &folder.path().join("ask")).map_err(failed)?;
        let child = Group(command.spawn().map_err(failed)?);

        let said = Arc::new(Mutex::new(Said::default()));
        let (ended, has_ended) = watch::channel(false);
        let (declined, mut unanswered) = mpsc::unbounded_channel();
        let supervisor = tokio::spawn(supervise(
            child,
            folder.path().to_owned(),
            said.clone(),
            askpass::serve(listener, self.access.clone(), declined),
            self.stop.subscribe(),
            ended,
        ));
        let tunnel = Tunnel {
            folder,
            said,
            ended: has_ended,
            supervisor: supervisor.abort_handle(),
        };

        // `ssh` makes the sockets right after it has logged in.
        let last = tunnel.socket(self.forwards.len().saturating_sub(1));
        let up = async {
            while !last.exists() {
                tokio::time::sleep(LOOK_EVERY).await;
            }
        };
        let mut ended = tunnel.ended.clone();
        let outcome = self.access.within(self.limit, async {
            tokio::select! {
                biased;
                Some(asked) = unanswered.recv() => Err(messages::unanswered(&asked.0, &self.host)),
                _ = ended.wait_for(|ended| *ended) => {
                    Err(messages::failure(&tunnel.said().lines, &self.host))
                }
                () = up => Ok(()),
            }
        });
        match outcome.await {
            Some(Ok(())) => {
                tunnel.said().lines.clear();
                Ok(tunnel)
            }
            Some(Err(error)) => Err(error),
            None => Err(ConnectError::unreachable(format!(
                "The SSH server {} didn't answer in time.",
                self.host
            ))),
        }
    }
}

#[async_trait]
impl Transport for Ssh {
    async fn prepare(&self) -> Result<(), ConnectError> {
        let mut tunnel = self.tunnel.lock().await;
        if !tunnel.as_ref().is_some_and(Tunnel::is_up) {
            // The old one goes first, and its folder with it.
            *tunnel = None;
            *tunnel = Some(self.start().await?);
        }
        Ok(())
    }

    async fn open(&self, target: &Target) -> io::Result<(Endpoint, BoxIo)> {
        let ix = self.targets.iter().position(|other| other == target);
        let ix = ix.ok_or(io::ErrorKind::InvalidInput)?;
        let socket = {
            let tunnel = self.tunnel.lock().await;
            let tunnel = tunnel.as_ref().ok_or(io::ErrorKind::NotConnected)?;
            tunnel.said().channel_problem = None;
            tunnel.socket(ix)
        };
        let stream = UnixStream::connect(&socket).await?;
        Ok((Endpoint::Tunnel(socket), Box::new(stream)))
    }

    async fn reopen(&self, endpoint: &Endpoint) -> io::Result<BoxIo> {
        match endpoint {
            Endpoint::Tunnel(socket) => Ok(Box::new(UnixStream::connect(socket).await?)),
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    async fn is_broken(&self) -> bool {
        // An `ssh` that ended just now is found out in a moment.
        tokio::time::sleep(SETTLE).await;
        let tunnel = self.tunnel.lock().await;
        tunnel.as_ref().is_some_and(|tunnel| !tunnel.is_up())
    }

    async fn problem(&self) -> Option<String> {
        // `ssh` says it just before it closes the stream.
        tokio::time::sleep(SETTLE).await;
        let tunnel = self.tunnel.lock().await;
        let tunnel = tunnel.as_ref()?;
        if !tunnel.is_up() {
            return Some(messages::failure(&tunnel.said().lines, &self.host).message);
        }
        tunnel.said().channel_problem.take()
    }
}

/// Sockets have short names, so not every place will do.
fn private_folder() -> io::Result<TempDir> {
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

/// Ends the tunnel even if this process is killed.
fn die_with_us(command: &mut Command) {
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
struct Group(Child);

impl Drop for Group {
    fn drop(&mut self) {
        // Without an id it has ended and been waited for, and the number may
        // belong to someone else by now.
        if let Some(id) = self.0.id().and_then(|id| i32::try_from(id).ok()) {
            // SAFETY: sends a signal to processes we started, nothing more.
            unsafe { libc::kill(-id, libc::SIGTERM) };
        }
    }
}

async fn supervise(
    mut child: Group,
    folder: PathBuf,
    said: Arc<Mutex<Said>>,
    answers: impl Future<Output = ()>,
    mut stop: watch::Receiver<bool>,
    ended: watch::Sender<bool>,
) {
    let stderr = child.0.stderr.take();
    let listen = async {
        let Some(stderr) = stderr else { return };
        let mut lines = BufReader::new(stderr).split(b'\n');
        while let Ok(Some(line)) = lines.next_segment().await {
            let line = String::from_utf8_lossy(&line).trim_end().to_owned();
            let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(problem) = messages::channel_problem(&line) {
                said.channel_problem = Some(problem);
            }
            if said.lines.len() == MAX_LINES {
                said.lines.remove(0);
            }
            said.lines.push(line);
        }
    };
    let run = async {
        // Its last words come before its end, unless a process it left behind
        // keeps the pipe open.
        let mut listen = std::pin::pin!(listen);
        tokio::select! {
            () = &mut listen => drop(child.0.wait().await),
            _ = child.0.wait() => {
                let _ = tokio::time::timeout(Duration::from_millis(200), listen).await;
            }
        }
    };
    tokio::select! {
        () = run => {}
        () = answers => {}
        _ = stop.wait_for(|stop| *stop) => {
            // The app quits, and won't get to drop the tunnel.
            let _ = std::fs::remove_dir_all(folder);
        }
    }
    drop(child);
    ended.send_replace(true);
}
