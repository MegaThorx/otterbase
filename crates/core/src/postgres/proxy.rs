//! A private door to the server for programs such as `pg_dump`.
//!
//! They connect to a socket in a folder that only the user can open. From
//! there on everything goes the same way as the sessions of the connection:
//! through its SSH tunnel, and encrypted with its settings. So these programs
//! need to know nothing about either.

use std::{io, path::Path, sync::Arc};

use tempfile::TempDir;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::{UnixListener, UnixStream},
    task::{AbortHandle, JoinSet},
};

use super::connect::Way;
use crate::{ConnectError, Connection, process::private_folder, transport::BoxIo};

/// Any number would do, as each door has a folder of its own.
pub const PORT: u16 = 5432;

/// Closes with everything that goes through it when it is dropped.
pub struct Proxy {
    folder: TempDir,
    accept: AbortHandle,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

impl Proxy {
    pub async fn open(connection: &Connection) -> Result<Self, ConnectError> {
        let (access, transport, _) = connection.way();
        let params = connection.profile().params.clone();
        let encrypted = connection.server().encryption.is_some();
        let way = Way::new(params, access, transport.clone(), encrypted).await?;
        let failed = |error: io::Error| {
            ConnectError::unreachable(format!("A private socket can't be made: {error}."))
        };
        let folder = private_folder().map_err(failed)?;
        let socket = folder.path().join(format!(".s.PGSQL.{PORT}"));
        let listener = UnixListener::bind(socket).map_err(failed)?;
        let accept = tokio::spawn(serve(listener, Arc::new(way))).abort_handle();
        Ok(Self { folder, accept })
    }

    pub fn folder(&self) -> &Path {
        self.folder.path()
    }
}

async fn serve(listener: UnixListener, way: Arc<Way>) {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            Ok((client, _)) = listener.accept() => {
                let way = way.clone();
                open.spawn(async move {
                    // Whatever goes wrong now, both sides notice themselves.
                    let _ = pass(client, &way).await;
                });
            }
            Some(_) = open.join_next() => {}
        }
    }
}

async fn pass(mut client: UnixStream, way: &Way) -> io::Result<()> {
    let server = match way.open().await {
        Ok(server) => server,
        Err(error) => {
            client.write_all(&refusal(&error.to_string())).await?;
            return client.shutdown().await;
        }
    };
    relay(client, server).await
}

/// An `ErrorResponse`, so that the program shows what is wrong.
fn refusal(message: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    for (kind, text) in [(b'S', "FATAL"), (b'C', "08001"), (b'M', message)] {
        fields.push(kind);
        fields.extend(text.bytes().filter(|byte| *byte != 0));
        fields.push(0);
    }
    fields.push(0);
    message_of(b'E', &fields)
}

fn message_of(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    let length = u32::try_from(body.len() + 4).unwrap_or(u32::MAX);
    out.extend(length.to_be_bytes());
    out.extend(body);
    out
}

async fn relay(client: UnixStream, server: BoxIo) -> io::Result<()> {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = tokio::io::split(server);
    let up = async {
        tokio::io::copy(&mut from_client, &mut to_server).await?;
        to_server.shutdown().await?;
        // The server has the last word.
        std::future::pending::<io::Result<()>>().await
    };
    let down = async {
        log_in(&mut from_server, &mut to_client).await?;
        tokio::io::copy(&mut from_server, &mut to_client).await?;
        to_client.shutdown().await
    };
    tokio::select! {
        result = up => result,
        result = down => result,
    }
}

/// Passes on what the server says until the login is under way.
///
/// The program doesn't know that the stream is encrypted. A server that
/// offers to tie the login to the encryption would make it give up, so it
/// doesn't get to see that offer.
async fn log_in(
    server: &mut (impl AsyncRead + Unpin),
    client: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    const AUTHENTICATION: u8 = b'R';
    const SASL: [u8; 4] = 10_u32.to_be_bytes();
    const LONGEST: usize = 64 * 1024;
    let kind = match server.read_u8().await {
        Ok(kind) => kind,
        // That is how a cancel request ends.
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
        Err(error) => return Err(error),
    };
    let length = server.read_u32().await?;
    let size = usize::try_from(length).unwrap_or(0).saturating_sub(4);
    if kind != AUTHENTICATION || size > LONGEST {
        client.write_u8(kind).await?;
        return client.write_u32(length).await;
    }
    let mut body = vec![0; size];
    server.read_exact(&mut body).await?;
    if let Some(names) = body.strip_prefix(&SASL) {
        let mut kept = SASL.to_vec();
        for name in names.split(|byte| *byte == 0) {
            if !name.is_empty() && !name.ends_with(b"-PLUS") {
                kept.extend(name);
                kept.push(0);
            }
        }
        kept.push(0);
        body = kept;
    }
    client.write_all(&message_of(kind, &body)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_offer_to_bind_the_login_is_left_out() {
        let offer = b"\0\0\0\x0aSCRAM-SHA-256-PLUS\0SCRAM-SHA-256\0\0";
        let mut out = Vec::new();
        let text = message_of(b'R', offer);
        log_in(&mut text.as_slice(), &mut out).await.unwrap();
        assert_eq!(out, message_of(b'R', b"\0\0\0\x0aSCRAM-SHA-256\0\0"));
        for text in [message_of(b'R', b"\0\0\0\0"), message_of(b'E', b""), vec![]] {
            let mut out = Vec::new();
            log_in(&mut text.as_slice(), &mut out).await.unwrap();
            assert_eq!(out, text);
        }
    }
}
