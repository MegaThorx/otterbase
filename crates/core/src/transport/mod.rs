//! Byte streams to a server, whatever way it is reached.
//!
//! A [`Transport`] only moves bytes: directly, or through an SSH tunnel.
//! Encryption is a layer the driver puts on top, because each protocol
//! negotiates it differently. A driver keeps the transport and the endpoint it
//! got, so that a cancel request takes exactly the same way as the connection.
//! All sessions of a connection share one transport, so there is one tunnel.

pub mod askpass;
mod direct;
mod hangup;
pub mod ssh;
pub mod tls;

use std::{fmt, io, net::SocketAddr, path::PathBuf, sync::Arc};

use async_trait::async_trait;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
};

use crate::{Access, ConnectError, ConnectionParams};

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
    /// Our end of a tunnel. Names are looked up at its far side.
    Tunnel(PathBuf),
}

#[async_trait]
pub trait Transport: Send + Sync + fmt::Debug {
    /// Sets up the way, unless it is there already. This may ask the user, so
    /// it takes as long as it takes. It is done before a driver connects.
    async fn prepare(&self) -> Result<(), ConnectError> {
        Ok(())
    }

    /// Opens a stream to a server.
    async fn open(&self, target: &Target) -> io::Result<(Endpoint, BoxIo)>;

    /// Opens another stream to the same server.
    async fn reopen(&self, endpoint: &Endpoint) -> io::Result<BoxIo>;

    /// Whether the way was there but is gone, so that [`Transport::prepare`]
    /// would set it up again.
    async fn is_broken(&self) -> bool {
        false
    }

    /// Why a stream that opened fine ended right away, if this layer knows.
    async fn problem(&self) -> Option<String> {
        None
    }
}

/// The way to the server that these parameters ask for. A driver names the
/// targets it is going to open. `stop` turns true when the app quits.
pub(crate) fn for_params(
    params: &ConnectionParams,
    targets: Vec<Target>,
    access: Arc<Access>,
    stop: watch::Sender<bool>,
) -> Result<Arc<dyn Transport>, ConnectError> {
    match &params.ssh {
        Some(settings) => ssh::transport(settings, params, targets, access, stop),
        None => Ok(Arc::new(Direct {
            keepalive: params.keepalive(),
        })),
    }
}
