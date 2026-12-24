//! One `ssh` for each stream, which goes through its input and output.
//!
//! Nothing listens anywhere, so nobody else can get in. The price is a login
//! for each session and each cancel request. Answers that last are only asked
//! for once, one-time codes every time.

use std::{
    io,
    path::PathBuf,
    pin::Pin,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use async_trait::async_trait;
use tempfile::TempDir;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    process::{ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, watch},
};

use super::{
    super::askpass,
    messages,
    said::{Said, listen},
};
use crate::{
    Access, ConnectError,
    private::private_folder,
    process::Group,
    transport::{BoxIo, Endpoint, Target, Transport},
};

/// How often to look whether it is in.
const LOOK_EVERY: Duration = Duration::from_millis(20);
/// How long news from `ssh` may take to get here.
const SETTLE: Duration = Duration::from_millis(50);
/// How long the last bytes may take to get out.
const LAST_WORDS: Duration = Duration::from_secs(3);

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
    /// One that is logged in already, for the first target.
    ready: tokio::sync::Mutex<Option<Stream>>,
    /// What went wrong last.
    problem: Arc<Mutex<Option<String>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
    ) -> Result<Self, ConnectError> {
        if targets.iter().any(|to| matches!(to, Target::Unix(_))) {
            return Err(ConnectError::unsupported(
                "On this system, an SSH tunnel can't lead to a socket. Use the name and the port \
                 of the database server instead.",
            ));
        }
        Ok(Self {
            arguments,
            host,
            targets,
            forwards,
            limit,
            access,
            stop,
            ready: tokio::sync::Mutex::default(),
            problem: Arc::default(),
        })
    }

    /// Returns once it has logged in. Whether the server behind it can be
    /// reached shows only later.
    async fn start(&self, ix: usize) -> Result<Stream, ConnectError> {
        let failed = |error: io::Error| {
            ConnectError::unreachable(match error.kind() {
                io::ErrorKind::NotFound if cfg!(windows) => {
                    "The program “ssh” isn't installed. Add “OpenSSH Client” to the optional \
                     features in the settings of Windows."
                        .to_owned()
                }
                io::ErrorKind::NotFound => "The program “ssh” isn't installed.".to_owned(),
                _ => format!("The SSH tunnel can't be started: {error}."),
            })
        };
        let forward = self.forwards.get(ix).map_or("", String::as_str);
        let can_ask = !cfg!(windows) || can_ask().await;
        let folder = private_folder().map_err(failed)?;
        let mut command = Command::new("ssh");
        // The first one counts, and it has to say when it is in.
        command.args(["-o", "LogLevel=VERBOSE"]);
        if !can_ask {
            command.args(["-o", "BatchMode=yes"]);
        }
        command.args(&self.arguments).args(["-W", forward]);
        // After `--` a host can't be mistaken for an option.
        command.arg("--").arg(&self.host);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let listener = askpass::listen(&mut command, &folder.path().join("ask")).map_err(failed)?;
        let mut group = Group::spawn(&mut command).map_err(failed)?;
        let (Some(input), Some(output)) = (group.child.stdin.take(), group.child.stdout.take())
        else {
            return Err(failed(io::ErrorKind::BrokenPipe.into()));
        };

        let said = Arc::new(Mutex::new(Said::default()));
        let (ended, mut has_ended) = watch::channel(false);
        let (declined, mut unanswered) = mpsc::unbounded_channel();
        let (open, closed) = oneshot::channel();
        tokio::spawn(supervise(
            group,
            folder,
            said.clone(),
            askpass::serve(listener, self.access.clone(), declined),
            self.stop.subscribe(),
            closed,
            ended,
            self.problem.clone(),
        ));
        let stream = Stream {
            input: Some(input),
            output,
            ended: has_ended.clone(),
            _open: open,
        };
        let up = async {
            while !lock(&said).is_in {
                tokio::time::sleep(LOOK_EVERY).await;
            }
        };
        let outcome = self.access.within(self.limit, async {
            tokio::select! {
                biased;
                Some(asked) = unanswered.recv() => Err(messages::unanswered(&asked.0, &self.host)),
                () = up => Ok(()),
                _ = has_ended.wait_for(|ended| *ended) => {
                    let mut error = messages::failure(&lock(&said).lines, &self.host);
                    if !can_ask {
                        error.message.push_str(TOO_OLD);
                    }
                    Err(error)
                }
            }
        });
        match outcome.await {
            Some(Ok(())) => {
                lock(&said).lines.clear();
                Ok(stream)
            }
            Some(Err(error)) => Err(error),
            None => Err(ConnectError::unreachable(format!(
                "The SSH server {} didn't answer in time.",
                self.host
            ))),
        }
    }

    async fn stream(&self, ix: usize) -> io::Result<BoxIo> {
        let ready = match ix {
            0 => self.ready.lock().await.take().filter(Stream::is_up),
            _ => None,
        };
        lock(&self.problem).take();
        let stream = match ready {
            Some(stream) => stream,
            None => self
                .start(ix)
                .await
                .map_err(|error| io::Error::other(error.message))?,
        };
        Ok(Box::new(stream))
    }
}

const TOO_OLD: &str = "\nThis version of OpenSSH can't ask for passwords here. Install 8.4 or \
                       newer, or use a key that needs no question.";

/// Whether the installed `ssh` asks through our program although it has no
/// terminal. Some versions of Windows 10 come with an older one.
async fn can_ask() -> bool {
    static KNOWN: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    let ask = || async {
        let mut command = Command::new("ssh");
        command
            .arg("-V")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let Ok(mut group) = Group::spawn(&mut command) else {
            // Starting it says why.
            return true;
        };
        let mut text = String::new();
        if let Some(mut stderr) = group.child.stderr.take() {
            let _ = tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut text).await;
        }
        version(&text).is_none_or(|version| version >= (8, 4))
    };
    *KNOWN.get_or_init(ask).await
}

/// The numbers in `OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2`.
fn version(text: &str) -> Option<(u32, u32)> {
    let name = text.split([',', ' ']).next()?.strip_prefix("OpenSSH_")?;
    let number = name.rsplit('_').next()?;
    let (major, minor) = number.split_once('.')?;
    let minor = minor.split(|c: char| !c.is_ascii_digit()).next()?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

#[async_trait]
impl Transport for Ssh {
    async fn prepare(&self) -> Result<(), ConnectError> {
        let mut ready = self.ready.lock().await;
        if !ready.as_ref().is_some_and(Stream::is_up) {
            *ready = None;
            *ready = Some(self.start(0).await?);
        }
        Ok(())
    }

    async fn open(&self, target: &Target) -> io::Result<(Endpoint, BoxIo)> {
        let ix = self.targets.iter().position(|other| other == target);
        let ix = ix.ok_or(io::ErrorKind::InvalidInput)?;
        let stream = self.stream(ix).await?;
        Ok((Endpoint::Tunnel(PathBuf::from(ix.to_string())), stream))
    }

    async fn reopen(&self, endpoint: &Endpoint) -> io::Result<BoxIo> {
        let Endpoint::Tunnel(number) = endpoint else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let ix = number.to_str().and_then(|number| number.parse().ok());
        self.stream(ix.ok_or(io::ErrorKind::InvalidInput)?).await
    }

    async fn problem(&self) -> Option<String> {
        // `ssh` says it just before it closes the stream.
        tokio::time::sleep(SETTLE).await;
        lock(&self.problem).take()
    }
}

/// Goes through an `ssh` that ends some time after this is dropped.
#[derive(Debug)]
struct Stream {
    /// `None` once it is shut down, which is the only way to tell `ssh`.
    input: Option<ChildStdin>,
    output: ChildStdout,
    ended: watch::Receiver<bool>,
    _open: oneshot::Sender<()>,
}

impl Stream {
    fn is_up(&self) -> bool {
        !*self.ended.borrow()
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.output).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.input {
            Some(input) => Pin::new(input).poll_write(cx, buf),
            None => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.input {
            Some(input) => Pin::new(input).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let flushed = self.as_mut().poll_flush(cx);
        if flushed.is_ready() {
            self.input = None;
        }
        flushed
    }
}

#[allow(clippy::too_many_arguments)]
async fn supervise(
    mut group: Group,
    // Holds the socket for questions.
    folder: TempDir,
    said: Arc<Mutex<Said>>,
    answers: impl Future<Output = ()>,
    mut stop: watch::Receiver<bool>,
    closed: oneshot::Receiver<()>,
    ended: watch::Sender<bool>,
    problem: Arc<Mutex<Option<String>>>,
) {
    let stderr = group.child.stderr.take();
    let run = async {
        let mut listen = std::pin::pin!(listen(stderr, &said));
        tokio::select! {
            () = &mut listen => drop(group.child.wait().await),
            _ = group.child.wait() => {
                let _ = tokio::time::timeout(Duration::from_millis(200), listen).await;
            }
        }
        let mut said = lock(&said);
        // It has nothing to say if the server hung up.
        *lock(&problem) = said.channel_problem.take();
    };
    let is_closed = async {
        let _ = closed.await;
        // It ends by itself after it has passed on what it got.
        tokio::time::sleep(LAST_WORDS).await;
    };
    tokio::select! {
        () = run => {}
        () = answers => {}
        () = is_closed => {}
        _ = stop.wait_for(|stop| *stop) => {}
    }
    drop(group);
    drop(folder);
    ended.send_replace(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions() {
        let old = "OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2";
        assert_eq!(version(old), Some((8, 1)));
        let new = "OpenSSH_10.0p2, OpenSSL 3.5.0 8 Apr 2025";
        assert_eq!(version(new), Some((10, 0)));
        assert_eq!(version("something else"), None);
    }
}
