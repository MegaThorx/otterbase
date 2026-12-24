//! A private door to the server for programs such as `mysqldump`.
//!
//! They connect to a socket in a folder that only the user can open. Otterbase
//! plays the server there until they are in, which takes no password, and logs
//! in on the real one the way it does for its own sessions: through the SSH
//! tunnel of the connection, encrypted with its settings, and with its
//! password. From then on it only passes bytes on. So these programs never
//! learn the password, and need to know nothing about the way.

use std::{io, path::PathBuf, sync::Arc};

use mysql_common::constants::CapabilityFlags;
use tempfile::TempDir;
use tokio::{
    net::{UnixListener, UnixStream},
    task::{AbortHandle, JoinSet},
};

use super::{connect, stream::Channel};
use crate::{ConnectError, Connection, process::private_folder, transport::BoxIo};

/// Closes with everything that goes through it when it is dropped.
pub struct Door {
    folder: TempDir,
    accept: AbortHandle,
}

impl Drop for Door {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// All that is offered to the programs. Whatever changes how results look is
/// left out, so that nothing has to be translated. So is encryption, which
/// happens on the other side, and reading files of this computer.
const OFFERED: CapabilityFlags = CapabilityFlags::CLIENT_LONG_PASSWORD
    .union(CapabilityFlags::CLIENT_FOUND_ROWS)
    .union(CapabilityFlags::CLIENT_LONG_FLAG)
    .union(CapabilityFlags::CLIENT_CONNECT_WITH_DB)
    .union(CapabilityFlags::CLIENT_IGNORE_SPACE)
    .union(CapabilityFlags::CLIENT_PROTOCOL_41)
    .union(CapabilityFlags::CLIENT_TRANSACTIONS)
    .union(CapabilityFlags::CLIENT_SECURE_CONNECTION)
    .union(CapabilityFlags::CLIENT_MULTI_STATEMENTS)
    .union(CapabilityFlags::CLIENT_MULTI_RESULTS)
    .union(CapabilityFlags::CLIENT_PS_MULTI_RESULTS)
    .union(CapabilityFlags::CLIENT_PLUGIN_AUTH);

/// What of it both sides have to agree on.
const PASSED_ON: CapabilityFlags = OFFERED.difference(CapabilityFlags::CLIENT_CONNECT_WITH_DB);

impl Door {
    /// `method` is a way to log in that the program knows. No password is
    /// asked for either way.
    pub async fn open(connection: &Connection, method: &'static str) -> Result<Self, ConnectError> {
        let failed = |error: io::Error| {
            ConnectError::unreachable(format!("A private socket can't be made: {error}."))
        };
        let folder = private_folder().map_err(failed)?;
        let door = Self {
            accept: tokio::spawn(serve(
                UnixListener::bind(folder.path().join(SOCKET)).map_err(failed)?,
                Arc::new(connection.clone()),
                method,
            ))
            .abort_handle(),
            folder,
        };
        Ok(door)
    }

    pub fn socket(&self) -> PathBuf {
        self.folder.path().join(SOCKET)
    }

    /// A name in there that nothing has.
    pub fn nothing(&self) -> PathBuf {
        self.folder.path().join("nothing")
    }
}

const SOCKET: &str = "mysql.sock";

async fn serve(listener: UnixListener, connection: Arc<Connection>, method: &'static str) {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            Ok((client, _)) = listener.accept() => {
                let connection = connection.clone();
                open.spawn(async move {
                    // Whatever goes wrong now, both sides notice themselves.
                    let _ = pass(client, &connection, method).await;
                });
            }
            Some(_) = open.join_next() => {}
        }
    }
}

async fn pass(client: UnixStream, connection: &Connection, method: &str) -> io::Result<()> {
    let mut channel = Channel::new(Box::new(client) as BoxIo);
    let greeting = greeting(&connection.server().version, method);
    channel.reply(&greeting).await?;
    let answer = channel.read().await?;
    let wanted = answer
        .first_chunk()
        .map_or(0, |bytes| u32::from_le_bytes(*bytes));
    let wire = CapabilityFlags::from_bits_truncate(wanted) & PASSED_ON;
    let (access, transport, _) = connection.way();
    let params = &connection.profile().params;
    let mut server = match connect::stream(params, access, transport, wire).await {
        Ok(server) => server,
        Err(error) => return channel.reply(&refusal(&error.to_string())).await,
    };
    // Nothing changed, no new row, and every statement is on its own.
    channel.reply(&[0, 0, 0, 2, 0, 0, 0]).await?;
    let (mut client, _) = channel.into_inner();
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

fn greeting(version: &str, method: &str) -> Vec<u8> {
    let [low, high, higher, highest] = OFFERED.bits().to_le_bytes();
    // Nobody checks what is made of it.
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let (first, second) = (&nonce[..8], &nonce[8..20]);
    let mut out = vec![10];
    out.extend(version.bytes().chain([0]));
    out.extend([1, 0, 0, 0]);
    out.extend(first.bytes().chain([0]));
    // The flags are around the character set, and that every statement is on
    // its own.
    out.extend([low, high, 45, 2, 0, higher, highest, 21]);
    out.extend([0; 10]);
    out.extend(second.bytes().chain([0]));
    out.extend(method.bytes().chain([0]));
    out
}

/// An error packet, so that the program shows what is wrong.
fn refusal(message: &str) -> Vec<u8> {
    let mut out = vec![0xff];
    // `CR_CONN_HOST_ERROR`
    out.extend(2003_u16.to_le_bytes());
    out.extend(b"#08S01");
    out.extend(message.bytes());
    out
}
