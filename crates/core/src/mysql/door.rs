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

use super::{
    connect, packets,
    stream::{Channel, INIT_DB},
};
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
        Self::with(connection, method, None)
    }

    /// The same for a program that somebody types into. When asked to stop, it
    /// ends a session by the number it was greeted with, so that has to be the
    /// real one.
    pub async fn open_typed(
        connection: &Connection,
        method: &'static str,
        read_only: bool,
    ) -> Result<Self, ConnectError> {
        Self::with(connection, method, Some(Typed { read_only }))
    }

    fn with(
        connection: &Connection,
        method: &'static str,
        typed: Option<Typed>,
    ) -> Result<Self, ConnectError> {
        let failed = |error: io::Error| {
            ConnectError::unreachable(format!("A private socket can't be made: {error}."))
        };
        let folder = private_folder().map_err(failed)?;
        let door = Self {
            accept: tokio::spawn(serve(
                UnixListener::bind(folder.path().join(SOCKET)).map_err(failed)?,
                Arc::new(connection.clone()),
                method,
                typed,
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

/// How a program that somebody types into gets in.
#[derive(Clone, Copy)]
struct Typed {
    /// Even if the connection isn't.
    read_only: bool,
}

async fn serve(
    listener: UnixListener,
    connection: Arc<Connection>,
    method: &'static str,
    typed: Option<Typed>,
) {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            Ok((client, _)) = listener.accept() => {
                let connection = connection.clone();
                open.spawn(async move {
                    // Whatever goes wrong now, both sides notice themselves.
                    let _ = match typed {
                        None => pass(client, &connection, method).await,
                        Some(typed) => lend(client, &connection, method, typed).await,
                    };
                });
            }
            Some(_) = open.join_next() => {}
        }
    }
}

async fn pass(client: UnixStream, connection: &Connection, method: &str) -> io::Result<()> {
    let mut channel = Channel::new(Box::new(client) as BoxIo);
    let greeting = greeting(&connection.server().version, method, 1);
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
    channel.reply(WELCOME).await?;
    let (mut client, _) = channel.into_inner();
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

/// Nothing changed, no new row, and every statement is on its own.
const WELCOME: &[u8] = &[0, 0, 0, 2, 0, 0, 0];

/// What is agreed on with the server before the program has said a word. It
/// never asks for more, and with less it only leaves something unused.
const EXPECTED: CapabilityFlags = PASSED_ON
    .difference(CapabilityFlags::CLIENT_FOUND_ROWS)
    .difference(CapabilityFlags::CLIENT_IGNORE_SPACE);

/// Logs in first, so that the program learns the number of its session.
async fn lend(
    client: UnixStream,
    connection: &Connection,
    method: &str,
    typed: Typed,
) -> io::Result<()> {
    let mut channel = Channel::new(Box::new(client) as BoxIo);
    let (access, transport, _) = connection.way();
    let mut params = connection.profile().params.clone();
    params.read_only |= typed.read_only;
    let lent = match connect::lend(&params, access, transport, EXPECTED).await {
        Ok(lent) => lent,
        Err(error) => return channel.reply(&early_refusal(&error.to_string())).await,
    };
    let mut server = lent.channel;
    let greeting = greeting(&connection.server().version, method, lent.id);
    channel.reply(&greeting).await?;
    let answer = Wish::read(&channel.read().await?);
    let more = answer.flags & PASSED_ON.difference(EXPECTED);
    if !more.is_empty() {
        let text = format!("The program asks for something unexpected: {more:?}.");
        return channel.reply(&refusal(&text)).await;
    }
    // When it comes back after a lost connection, it wants the last one.
    if let Some(database) = answer.database
        && database != params.database
    {
        server.command(INIT_DB, &database).await?;
        let said = server.read().await?;
        if packets::is_error(&said) {
            return channel.reply(&said).await;
        }
    }
    channel.reply(WELCOME).await?;
    let (mut client, _) = channel.into_inner();
    let (mut server, _) = server.into_inner();
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

/// How a program answers the greeting, without what it says about passwords.
#[derive(Debug, PartialEq)]
struct Wish {
    flags: CapabilityFlags,
    database: Option<String>,
}

impl Wish {
    fn read(answer: &[u8]) -> Self {
        let flags = answer
            .first_chunk()
            .map_or(0, |bytes| u32::from_le_bytes(*bytes));
        let flags = CapabilityFlags::from_bits_truncate(flags);
        let database = || {
            // The largest packet, the character set, and room to grow
            let rest = answer.get(32..)?;
            let user = rest.iter().position(|byte| *byte == 0)?;
            let rest = &rest[user + 1..];
            let proof = usize::from(*rest.first()?);
            let rest = rest.get(1 + proof..)?;
            let end = rest.iter().position(|byte| *byte == 0)?;
            let name = String::from_utf8(rest[..end].to_vec()).ok()?;
            (!name.is_empty()).then_some(name)
        };
        let is_named = flags.contains(CapabilityFlags::CLIENT_CONNECT_WITH_DB);
        Self {
            flags,
            database: is_named.then(database).flatten(),
        }
    }
}

fn greeting(version: &str, method: &str, session: u64) -> Vec<u8> {
    let [low, high, higher, highest] = OFFERED.bits().to_le_bytes();
    // Nobody checks what is made of it.
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let (first, second) = (&nonce[..8], &nonce[8..20]);
    let mut out = vec![10];
    out.extend(version.bytes().chain([0]));
    // Only as much of it as there is room for, as the server does.
    out.extend(&session.to_le_bytes()[..4]);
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

/// The same instead of a greeting, where there is no room for the state.
fn early_refusal(message: &str) -> Vec<u8> {
    let mut out = refusal(message);
    out.drain(3..9);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_which_database_a_program_wants() {
        let answer = |flags: CapabilityFlags, rest: &[u8]| {
            let mut out = flags.bits().to_le_bytes().to_vec();
            out.extend([0; 28]);
            out.extend(rest);
            out
        };
        let named = CapabilityFlags::CLIENT_CONNECT_WITH_DB;
        let wish = |flags, rest| Wish::read(&answer(flags, rest)).database;
        let full = b"otter\0\x03\0abshop\0mysql_native_password\0";
        assert_eq!(wish(named, full).as_deref(), Some("shop"));
        assert_eq!(wish(CapabilityFlags::empty(), full), None);
        for end in 0..full.len() - 1 {
            wish(named, &full[..end]);
        }
        assert_eq!(Wish::read(&[]).database, None);
    }
}
