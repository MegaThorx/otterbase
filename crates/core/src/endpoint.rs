use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll, ready},
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_postgres::{Config, config::Host};

pub(crate) trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// The exact server a session is connected to, so that a cancel request
/// reaches the same one even if a host name has several addresses.
#[derive(Clone)]
pub(crate) enum Endpoint {
    Tcp(SocketAddr),
    #[cfg(unix)]
    Unix(std::path::PathBuf),
}

impl Endpoint {
    pub(crate) async fn open(&self) -> io::Result<Box<dyn Io>> {
        match self {
            Self::Tcp(address) => tcp(TcpStream::connect(address).await?),
            #[cfg(unix)]
            Self::Unix(path) => Ok(Box::new(tokio::net::UnixStream::connect(path).await?)),
        }
    }
}

fn tcp(stream: TcpStream) -> io::Result<Box<dyn Io>> {
    stream.set_nodelay(true)?;
    Ok(Box::new(stream))
}

/// Opens a connection to the first host in `config` that answers.
pub(crate) async fn dial(config: &Config) -> io::Result<(Endpoint, Box<dyn Io>)> {
    let ports = config.get_ports();
    let port = |ix: usize| ports.get(ix).or(ports.first()).copied().unwrap_or(5432);
    let mut last_error = io::Error::new(io::ErrorKind::InvalidInput, "the URL has no host");

    let addresses = config.get_hostaddrs();
    if !addresses.is_empty() {
        for (ix, address) in addresses.iter().enumerate() {
            match TcpStream::connect((*address, port(ix))).await {
                Ok(stream) => return Ok((Endpoint::Tcp(stream.peer_addr()?), tcp(stream)?)),
                Err(error) => last_error = error,
            }
        }
        return Err(last_error);
    }
    for (ix, host) in config.get_hosts().iter().enumerate() {
        match host {
            Host::Tcp(host) => match TcpStream::connect((host.as_str(), port(ix))).await {
                Ok(stream) => return Ok((Endpoint::Tcp(stream.peer_addr()?), tcp(stream)?)),
                Err(error) => last_error = error,
            },
            #[cfg(unix)]
            Host::Unix(directory) => {
                let endpoint = Endpoint::Unix(directory.join(format!(".s.PGSQL.{}", port(ix))));
                match endpoint.open().await {
                    Ok(stream) => return Ok((endpoint, stream)),
                    Err(error) => last_error = error,
                }
            }
        }
    }
    Err(last_error)
}

/// A stream whose shutdown finishes only once the server has hung up.
///
/// Postgres closes a cancel connection after it has signalled the running
/// query. Without waiting for that, the signal could arrive late and stop the
/// next query instead.
pub(crate) struct WaitForHangup(pub(crate) Box<dyn Io>);

impl AsyncRead for WaitForHangup {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for WaitForHangup {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            let mut bytes = [0; 64];
            let mut buf = ReadBuf::new(&mut bytes);
            ready!(Pin::new(&mut self.0).poll_read(cx, &mut buf))?;
            if buf.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
        }
    }
}
