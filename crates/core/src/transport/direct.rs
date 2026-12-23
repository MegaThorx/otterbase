use std::{io, net::SocketAddr, time::Duration};

use async_trait::async_trait;
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use socket2::{SockRef, TcpKeepalive};
use tokio::net::TcpStream;

use super::{BoxIo, Endpoint, Target, Transport};

/// How long an address gets before the next one is tried as well.
const NEXT_ADDRESS_AFTER: Duration = Duration::from_millis(500);

/// Plain TCP and Unix sockets.
#[derive(Debug)]
pub struct Direct {
    /// See [`ConnectionParams::keepalive`](crate::ConnectionParams::keepalive).
    pub keepalive: Option<Duration>,
}

#[async_trait]
impl Transport for Direct {
    async fn open(&self, target: &Target) -> io::Result<(Endpoint, BoxIo)> {
        match target {
            Target::Tcp { host, port } => {
                let addresses = tokio::net::lookup_host((host.as_str(), *port)).await?;
                let stream = first_to_answer(addresses).await?;
                Ok((Endpoint::Tcp(stream.peer_addr()?), self.tcp(stream)?))
            }
            Target::Unix(path) => Ok((Endpoint::Unix(path.clone()), unix(path).await?)),
        }
    }

    async fn reopen(&self, endpoint: &Endpoint) -> io::Result<BoxIo> {
        match endpoint {
            Endpoint::Tcp(address) => self.tcp(TcpStream::connect(address).await?),
            Endpoint::Unix(path) => unix(path).await,
            Endpoint::Tunnel(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

impl Direct {
    fn tcp(&self, stream: TcpStream) -> io::Result<BoxIo> {
        self.set_up(&stream)?;
        Ok(Box::new(stream))
    }

    fn set_up(&self, stream: &TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        if let Some(idle) = self.keepalive {
            // Gives up after about as long again as it waited for the first.
            let keepalive = TcpKeepalive::new()
                .with_time(idle)
                .with_interval((idle / 4).max(Duration::from_secs(1)));
            #[cfg(not(any(target_os = "openbsd", target_os = "windows")))]
            let keepalive = keepalive.with_retries(4);
            let socket = SockRef::from(stream);
            socket.set_tcp_keepalive(&keepalive)?;
            // Keepalive doesn't run while something we sent is unanswered.
            #[cfg(target_os = "linux")]
            socket.set_tcp_user_timeout(Some(idle * 2))?;
        }
        Ok(())
    }
}

/// Tries the addresses of a host in their order, without letting one that
/// never answers hold up the others.
async fn first_to_answer(addresses: impl Iterator<Item = SocketAddr>) -> io::Result<TcpStream> {
    let mut addresses = addresses.peekable();
    let mut attempts = FuturesUnordered::new();
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "the host has no address");
    loop {
        if let Some(address) = addresses.next() {
            attempts.push(TcpStream::connect(address));
        }
        let more = addresses.peek().is_some();
        tokio::select! {
            result = attempts.next() => match result {
                Some(Ok(stream)) => return Ok(stream),
                Some(Err(error)) => last_error = error,
                None => return Err(last_error),
            },
            () = tokio::time::sleep(NEXT_ADDRESS_AFTER), if more => {}
        }
    }
}

#[cfg(unix)]
async fn unix(path: &std::path::Path) -> io::Result<BoxIo> {
    Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
}

#[cfg(not(unix))]
async fn unix(_: &std::path::Path) -> io::Result<BoxIo> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_dead_network_is_noticed() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        for idle in [None, Some(Duration::from_secs(60))] {
            let stream = TcpStream::connect(address).await.unwrap();
            Direct { keepalive: idle }.set_up(&stream).unwrap();
            let socket = SockRef::from(&stream);
            assert_eq!(socket.keepalive().unwrap(), idle.is_some());
            #[cfg(target_os = "linux")]
            if let Some(idle) = idle {
                assert_eq!(socket.tcp_keepalive_time().unwrap(), idle);
            }
        }
    }
}
