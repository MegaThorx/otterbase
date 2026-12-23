use std::io;

use async_trait::async_trait;
use tokio::net::TcpStream;

use super::{BoxIo, Endpoint, Target, Transport};

/// Plain TCP and Unix sockets.
#[derive(Debug)]
pub struct Direct;

#[async_trait]
impl Transport for Direct {
    async fn open(&self, targets: &[Target]) -> io::Result<(Endpoint, BoxIo)> {
        let mut last_error = io::Error::new(io::ErrorKind::InvalidInput, "no host is given");
        for target in targets {
            match open(target).await {
                Ok(opened) => return Ok(opened),
                Err(error) => last_error = error,
            }
        }
        Err(last_error)
    }

    async fn reopen(&self, endpoint: &Endpoint) -> io::Result<BoxIo> {
        match endpoint {
            Endpoint::Tcp(address) => tcp(TcpStream::connect(address).await?),
            Endpoint::Unix(path) => unix(path).await,
            Endpoint::Remote { .. } => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

async fn open(target: &Target) -> io::Result<(Endpoint, BoxIo)> {
    match target {
        Target::Tcp { host, port } => {
            let stream = TcpStream::connect((host.as_str(), *port)).await?;
            Ok((Endpoint::Tcp(stream.peer_addr()?), tcp(stream)?))
        }
        Target::Unix(path) => Ok((Endpoint::Unix(path.clone()), unix(path).await?)),
    }
}

fn tcp(stream: TcpStream) -> io::Result<BoxIo> {
    stream.set_nodelay(true)?;
    Ok(Box::new(stream))
}

#[cfg(unix)]
async fn unix(path: &std::path::Path) -> io::Result<BoxIo> {
    Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
}

#[cfg(not(unix))]
async fn unix(_: &std::path::Path) -> io::Result<BoxIo> {
    Err(io::ErrorKind::Unsupported.into())
}
