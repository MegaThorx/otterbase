use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use socket2::{Domain, SockAddr, SockRef, Socket, Type};
use tokio::{
    io::Interest,
    net::{
        TcpStream,
        windows::named_pipe::{NamedPipeServer, ServerOptions},
    },
};

use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

use crate::{private::OnlyUser, transport::BoxIo};

/// Where Windows has its named pipes.
const PIPES: &str = r"\\.\pipe\";
/// How long to wait if too many come at once.
const PATIENCE: Duration = Duration::from_secs(5);

/// It isn't one for TCP, but tokio does no more with it than with any socket.
pub type Stream = TcpStream;

fn socket() -> io::Result<Socket> {
    Socket::new(Domain::UNIX, Type::STREAM, None)
}

fn for_tokio(socket: Socket) -> io::Result<TcpStream> {
    socket.set_nonblocking(true)?;
    TcpStream::from_std(socket.into())
}

pub struct Listener(TcpStream);

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let socket = socket()?;
        socket.bind(&SockAddr::unix(path)?)?;
        socket.listen(64)?;
        for_tokio(socket).map(Self)
    }

    pub async fn accept(&self) -> io::Result<Stream> {
        // Its own `accept` would stumble over an address that isn't TCP's.
        let accept = || Ok(SockRef::from(&self.0).accept()?.0);
        for_tokio(self.0.async_io(Interest::READABLE, accept).await?)
    }
}

/// Takes no time worth waiting for, as the other side is on this computer.
pub async fn connect(path: &Path) -> io::Result<Stream> {
    let socket = socket()?;
    socket.connect(&SockAddr::unix(path)?)?;
    for_tokio(socket)
}

/// Where our own programs connect to, and those of MySQL. Only the user can
/// open it, and nobody from another computer.
pub struct PipeListener {
    name: OsString,
    /// The one that the next program gets.
    next: NamedPipeServer,
}

impl PipeListener {
    /// Pipes are in no folder, so it has a name that nobody can guess.
    pub fn open(_: &Path) -> io::Result<Self> {
        let name = OsString::from(format!("otterbase-{}", uuid::Uuid::new_v4().simple()));
        let next = pipe(&name, true)?;
        Ok(Self { name, next })
    }

    /// What the programs know it by.
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub async fn accept(&mut self) -> io::Result<BoxIo> {
        self.next.connect().await?;
        // Before this one is handed on, or nobody would be there for a moment.
        let next = pipe(&self.name, false)?;
        Ok(Box::new(std::mem::replace(&mut self.next, next)))
    }
}

fn pipe(name: &OsStr, is_first: bool) -> io::Result<NamedPipeServer> {
    let mut path = OsString::from(PIPES);
    path.push(name);
    let access = OnlyUser::thing()?;
    let mut attributes = access.attributes();
    let mut options = ServerOptions::new();
    options
        // Fails if somebody else has made one with this name.
        .first_pipe_instance(is_first)
        .reject_remote_clients(true);
    // SAFETY: the attributes and what they point to live until the end.
    unsafe { options.create_with_security_attributes_raw(path, (&raw mut attributes).cast()) }
}

/// For programs that do nothing else meanwhile.
pub fn connect_pipe(name: &OsStr) -> io::Result<File> {
    let mut path = OsString::from(PIPES);
    path.push(name);
    let start = Instant::now();
    loop {
        match File::options().read(true).write(true).open(&path) {
            // Others came at the same moment. The next one is on its way.
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && start.elapsed() < PATIENCE =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}
