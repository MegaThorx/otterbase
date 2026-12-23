//! Byte streams to a server, whatever way it is reached.
//!
//! A [`Transport`] only moves bytes: directly, or later through an SSH tunnel.
//! Encryption is a layer the driver puts on top, because each protocol
//! negotiates it differently. A driver keeps the transport and the endpoint it
//! got, so that a cancel request takes exactly the same way as the connection.

mod direct;
mod hangup;
pub mod ssh;
pub mod tls;

use std::{fmt, io, net::SocketAddr, path::PathBuf, sync::Arc};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{ConnectError, ConnectionParams};

pub use direct::Direct;
pub(crate) use hangup::WaitForHangup;

pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

pub type BoxIo = Box<dyn Io>;

/// Where a driver wants to go, before any name is looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Tcp { host: String, port: u16 },
    Unix(PathBuf),
}

/// The exact server a session is connected to, so that a cancel request
/// reaches the same one even if a host name has several addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Tcp(SocketAddr),
    Unix(PathBuf),
    /// A name that only the far side of a tunnel can look up.
    Remote {
        host: String,
        port: u16,
    },
}

#[async_trait]
pub trait Transport: Send + Sync + fmt::Debug {
    /// Opens a stream to the first target that answers.
    async fn open(&self, targets: &[Target]) -> io::Result<(Endpoint, BoxIo)>;

    /// Opens another stream to the same server.
    async fn reopen(&self, endpoint: &Endpoint) -> io::Result<BoxIo>;
}

/// The way to the server that these parameters ask for.
pub fn for_params(params: &ConnectionParams) -> Result<Arc<dyn Transport>, ConnectError> {
    match &params.ssh {
        Some(settings) => ssh::transport(settings),
        None => Ok(Arc::new(Direct)),
    }
}
