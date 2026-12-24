use std::{
    ffi::{OsStr, OsString},
    io,
    os::unix::net,
    path::Path,
};

use tokio::net::UnixListener;
pub use tokio::net::UnixStream as Stream;

use crate::transport::BoxIo;

pub struct Listener(UnixListener);

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        UnixListener::bind(path).map(Self)
    }

    pub async fn accept(&self) -> io::Result<Stream> {
        Ok(self.0.accept().await?.0)
    }
}

pub async fn connect(path: &Path) -> io::Result<Stream> {
    Stream::connect(path).await
}

/// Where our own programs connect to, and those of MySQL.
pub struct PipeListener {
    listener: Listener,
    name: OsString,
}

impl PipeListener {
    pub fn open(path: &Path) -> io::Result<Self> {
        let listener = Listener::bind(path)?;
        Ok(Self {
            listener,
            name: path.into(),
        })
    }

    /// What the programs know it by.
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub async fn accept(&mut self) -> io::Result<BoxIo> {
        Ok(Box::new(self.listener.accept().await?))
    }
}

/// For programs that do nothing else meanwhile.
pub fn connect_pipe(name: &OsStr) -> io::Result<net::UnixStream> {
    net::UnixStream::connect(name)
}
