use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use mysql_common::{
    auth::plugins::{self, ChallengeResponsePlugin as _},
    constants::{CapabilityFlags, MariadbCapabilities},
    io::ParseBuf,
    packets::{AuthPlugin, AuthSwitchRequest, HandshakePacket, HandshakeResponse, SslRequest},
    proto::MySerialize as _,
};

use super::{
    dialect::MySqlDialect,
    packets,
    run::MySqlConnection,
    stream::{Channel, execute, query},
};
use crate::{
    Capabilities, ConnectError, ConnectErrorKind, ConnectionParams, Credentials, Dialect as _,
    Password, QueryError, ServerInfo, TlsMode, TlsSettings,
    session::Status,
    transport::{self, BoxIo, Endpoint, Target, Transport, tls},
};

/// Everything needed to log in again on the very same server, which is how a
/// statement is stopped.
pub(super) struct Route {
    transport: Arc<dyn Transport>,
    endpoint: Endpoint,
    /// The name a certificate has to be for.
    host: String,
    tls: TlsSettings,
    user: String,
    password: Option<Password>,
}

/// What was agreed on with the server.
#[derive(Debug, Clone, Copy)]
pub(super) struct Agreed {
    /// Results end the old way, with a packet of their own behind the columns.
    pub old_ends: bool,
    /// Column descriptions have an extra field.
    pub extended: bool,
}

/// The longest the server waits for us to take more rows, in seconds. The
/// default is a minute, after which it would give up on a paused result. The
/// server counts in milliseconds with 32 bits, so there isn't much more.
const PATIENCE: u32 = 2_000_000;

/// The shortest idle time before the server hangs up, in seconds. It is also
/// the server's own default.
const IDLE: u32 = 28_800;

pub(super) async fn connect(
    params: &ConnectionParams,
    credentials: &Credentials,
) -> Result<MySqlConnection, ConnectError> {
    let label = params.label();
    let transport = transport::for_params(params)?;
    let targets: Vec<_> = params
        .hosts()
        .map(|(host, port)| target(host, port))
        .collect();
    let (endpoint, stream) = transport
        .open(&targets)
        .await
        .map_err(|error| ConnectError::unreachable(format!("Couldn't reach {label}: {error}")))?;
    let route = Route {
        transport,
        endpoint,
        host: params.host.clone(),
        tls: params.tls.clone(),
        user: match params.user.is_empty() {
            true => system_user(),
            false => params.user.clone(),
        },
        password: credentials.password.clone(),
    };
    let (mut channel, agreed) = route.log_in(stream, &params.database).await?;
    let greeting = set_up(&mut channel, agreed, params.read_only).await?;
    let status = Arc::new(Status::default());
    let (packets, writer) = channel.split(status.clone());
    Ok(MySqlConnection::new(
        packets,
        writer,
        agreed,
        route,
        status,
        greeting,
        params.read_only,
    ))
}

fn target(host: &str, port: u16) -> Target {
    match host.starts_with('/') {
        true => Target::Unix(Path::new(host).to_owned()),
        false => Target::Tcp {
            host: host.to_owned(),
            port,
        },
    }
}

fn system_user() -> String {
    ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .unwrap_or_default()
}

/// What the server says about itself once we are in.
pub(super) struct Greeting {
    pub info: ServerInfo,
    /// The number to stop this session by.
    pub id: u64,
    /// Tells this server from another one behind the same address.
    pub identity: String,
}

/// Tells one server from another. Both names can be read by everyone.
pub(super) const IDENTITY: &str = "concat(@@hostname, ':', @@port, ':', @@datadir)";

async fn set_up(
    channel: &mut Channel,
    agreed: Agreed,
    read_only: bool,
) -> Result<Greeting, ConnectError> {
    let rejected = |error: QueryError| ConnectError::new(ConnectErrorKind::Server, error.message);
    execute(channel, "set names utf8mb4")
        .await
        .map_err(rejected)?;
    let sql = format!(
        "select version(), connection_id(), {IDENTITY}, @@session.sql_mode, \
                       @@session.wait_timeout"
    );
    let rows = query(channel, &sql, agreed.old_ends)
        .await
        .map_err(rejected)?;
    let mut cells = rows
        .into_iter()
        .flatten()
        .map(|cell| cell.unwrap_or_default());
    let mut next = || cells.next().unwrap_or_default();
    let (version, id, identity, modes, idle) = (next(), next(), next(), next(), next());

    let modes = MySqlDialect.quote_literal(&readable_modes(&modes));
    execute(channel, &format!("set session sql_mode = {modes}"))
        .await
        .map_err(rejected)?;
    // Not every server or proxy lets us, and most results don't need it.
    let idle = idle.parse().unwrap_or(IDLE).max(IDLE);
    let patience =
        format!("set session net_write_timeout = {PATIENCE}, session wait_timeout = {idle}");
    let _ = execute(channel, &patience).await;
    if read_only {
        execute(channel, READ_ONLY).await.map_err(|error| {
            ConnectError::new(
                ConnectErrorKind::Server,
                format!("The server can't make the connection read-only: {error}"),
            )
        })?;
    }
    Ok(Greeting {
        info: server_info(&version),
        id: id.parse().unwrap_or_default(),
        identity,
    })
}

/// Also ends the effect of a `set transaction read write`.
pub(super) const READ_ONLY: &str = "set session transaction read only";

/// Leaves out the modes that change how SQL is read, as the editor, quoting,
/// and the read-only check all rely on that.
fn readable_modes(modes: &str) -> String {
    const CONFUSING: [&str; 10] = [
        "ANSI_QUOTES",
        "NO_BACKSLASH_ESCAPES",
        // These only stand for several others.
        "ANSI",
        "DB2",
        "MAXDB",
        "MSSQL",
        "MYSQL323",
        "MYSQL40",
        "ORACLE",
        "POSTGRESQL",
    ];
    let modes: Vec<_> = modes
        .split(',')
        .filter(|mode| !CONFUSING.contains(mode))
        .collect();
    modes.join(",")
}

fn server_info(version: &str) -> ServerInfo {
    let is_maria = version.contains("MariaDB");
    // Builds add their own names, as in `11.8.2-MariaDB-ubu2404-log`.
    let number = version.split(['-', '+', ' ']).next().unwrap_or_default();
    let mut parts = number.split('.').map(|part| part.parse().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    let (major, minor): (u32, u32) = (next(), next());
    ServerInfo {
        version: match is_maria {
            true => format!("{number}-MariaDB"),
            false => number.to_owned(),
        },
        major,
        capabilities: Capabilities {
            schemas: true,
            read_only_sessions: true,
            transactions: true,
            transactional_ddl: false,
            explain: true,
            materialized_views: false,
            partitions: true,
            functions: true,
            procedures: true,
            triggers: true,
            sequences: is_maria && (major, minor) >= (10, 3),
            enums: false,
            domains: false,
            extensions: false,
            row_policies: false,
            roles: is_maria || major >= 8,
            copy: false,
            sessions: true,
        },
    }
}

struct Secrets<'a> {
    password: &'a [u8],
    nonce: Vec<u8>,
    is_local: bool,
    is_encrypted: bool,
}

impl plugins::Context for &Secrets<'_> {
    fn pass(&self) -> &[u8] {
        self.password
    }

    fn is_ipc_transport(&self) -> bool {
        self.is_local
    }

    fn is_tls_transport(&self) -> bool {
        self.is_encrypted
    }

    fn scramble(&self) -> &[u8] {
        &self.nonce
    }

    fn server_key_pem(&self) -> Option<&[u8]> {
        None
    }
}

impl Route {
    /// Another connection to the same server.
    pub async fn reopen(&self) -> Result<(Channel, Agreed), ConnectError> {
        let stream = self.transport.reopen(&self.endpoint).await;
        let stream = stream.map_err(|error| ConnectError::unreachable(error.to_string()))?;
        self.log_in(stream, "").await
    }

    async fn log_in(
        &self,
        stream: BoxIo,
        database: &str,
    ) -> Result<(Channel, Agreed), ConnectError> {
        let mut channel = Channel::new(stream);
        let greeting = channel.read().await.map_err(hung_up)?;
        if packets::is_error(&greeting) {
            return Err(refused(&greeting));
        }
        let greeting: HandshakePacket<'_> = ParseBuf(&greeting)
            .parse::<HandshakePacket<'_>>(())
            .map(HandshakePacket::into_owned)
            .map_err(|_| no_mysql())?;
        if greeting.protocol_version() != 10 {
            return Err(no_mysql());
        }
        let offered = greeting.capabilities();
        // MariaDB says so by leaving out a flag that every MySQL has.
        let is_maria = !offered.contains(CapabilityFlags::CLIENT_LONG_PASSWORD);
        let mut capabilities = (CapabilityFlags::CLIENT_PROTOCOL_41
            | CapabilityFlags::CLIENT_LONG_FLAG
            | CapabilityFlags::CLIENT_TRANSACTIONS
            | CapabilityFlags::CLIENT_SECURE_CONNECTION
            | CapabilityFlags::CLIENT_MULTI_RESULTS
            | CapabilityFlags::CLIENT_PS_MULTI_RESULTS
            | CapabilityFlags::CLIENT_PLUGIN_AUTH
            | CapabilityFlags::CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA
            | CapabilityFlags::CLIENT_CONNECT_ATTRS
            | CapabilityFlags::CLIENT_DEPRECATE_EOF)
            & offered;
        if !capabilities.contains(CapabilityFlags::CLIENT_PROTOCOL_41) {
            return Err(ConnectError::unsupported("This server is too old."));
        }
        let extras = match is_maria {
            true => {
                greeting.mariadb_ext_capabilities()
                    & MariadbCapabilities::MARIADB_CLIENT_EXTENDED_METADATA
            }
            false => {
                capabilities |= CapabilityFlags::CLIENT_LONG_PASSWORD;
                MariadbCapabilities::empty()
            }
        };

        let is_local = matches!(self.endpoint, Endpoint::Unix(_));
        let is_encrypted = self.wants_encryption(is_local, offered)?;
        if is_encrypted {
            capabilities |= CapabilityFlags::CLIENT_SSL;
            let mut request = Vec::new();
            SslRequest::new(capabilities, MAX_PACKET, UTF8MB4)
                .with_mariadb_capabilities(extras)
                .serialize(&mut request);
            channel.reply(&request).await.map_err(hung_up)?;
            let (stream, sequence) = channel.into_inner();
            let stream = tls::encrypt(stream, &self.host, &self.tls).await?;
            channel = Channel::resume(stream, sequence);
        }

        let password = self.password.as_ref().map_or("", Password::reveal);
        let mut secrets = Secrets {
            password: password.as_bytes(),
            nonce: greeting.nonce(),
            is_local,
            is_encrypted,
        };
        // A method that isn't safe to guess with is only used if the server
        // insists.
        let plugin = match greeting.auth_plugin() {
            Some(plugin @ (AuthPlugin::CachingSha2Password | AuthPlugin::Ed25519)) => plugin,
            _ => AuthPlugin::MysqlNativePassword,
        };
        let mut method = plugin.init().map_err(|_| unknown_method(&plugin))?;
        let answer = method
            .run(&secrets, &secrets.nonce)
            .map_err(method_failed)?;
        let attributes = HashMap::from([("program_name".to_owned(), "Otterbase".to_owned())]);
        let mut response = Vec::new();
        HandshakeResponse::new(
            answer.data(),
            (8, 0, 0),
            Some(self.user.as_bytes()),
            (!database.is_empty()).then_some(database.as_bytes()),
            offered
                .contains(CapabilityFlags::CLIENT_PLUGIN_AUTH)
                .then(|| plugin.borrow()),
            capabilities,
            offered
                .contains(CapabilityFlags::CLIENT_CONNECT_ATTRS)
                .then_some(attributes),
            MAX_PACKET,
        )
        .with_mariadb_ext_capabilities(extras)
        .serialize(&mut response);
        channel.reply(&response).await.map_err(hung_up)?;

        loop {
            let packet = channel.read().await.map_err(hung_up)?;
            let answer = match packet.first() {
                Some(0) => break,
                Some(0xff) => return Err(refused(&packet)),
                Some(1) => method.run(&secrets, &packet[1..]).map_err(method_failed)?,
                Some(0xfe) if packet.len() > 1 => {
                    let request: AuthSwitchRequest<'_> =
                        ParseBuf(&packet).parse(()).map_err(|_| no_mysql())?;
                    let plugin = request.auth_plugin();
                    if let AuthPlugin::Other(name) = &plugin
                        && matches!(&name[..], b"" | b"auth_socket" | b"unix_socket")
                    {
                        // The server asks the system who we are.
                        channel.reply(&[]).await.map_err(hung_up)?;
                        continue;
                    }
                    let is_safe = is_local || is_encrypted;
                    if plugin == AuthPlugin::MysqlClearPassword && !is_safe {
                        return Err(ConnectError::unsupported(
                            "The server wants the password in plain text, which needs an \
                             encrypted connection.",
                        ));
                    }
                    if plugin == AuthPlugin::MysqlOldPassword {
                        return Err(unknown_method(&plugin));
                    }
                    method = plugin.init().map_err(|_| unknown_method(&plugin))?;
                    secrets.nonce = request.plugin_data().to_vec();
                    method
                        .run(&secrets, &secrets.nonce)
                        .map_err(method_failed)?
                }
                Some(0xfe) => return Err(unknown_method(&AuthPlugin::MysqlOldPassword)),
                _ => return Err(no_mysql()),
            };
            if let Some(data) = answer.data() {
                channel.reply(data).await.map_err(hung_up)?;
            }
        }
        let agreed = Agreed {
            old_ends: !capabilities.contains(CapabilityFlags::CLIENT_DEPRECATE_EOF),
            extended: extras.contains(MariadbCapabilities::MARIADB_CLIENT_EXTENDED_METADATA),
        };
        Ok((channel, agreed))
    }

    fn wants_encryption(
        &self,
        is_local: bool,
        offered: CapabilityFlags,
    ) -> Result<bool, ConnectError> {
        let can = offered.contains(CapabilityFlags::CLIENT_SSL);
        match self.tls.mode {
            TlsMode::Disable => Ok(false),
            TlsMode::Prefer => Ok(tls::AVAILABLE && can && !is_local),
            _ if can => Ok(true),
            _ => Err(ConnectError::unsupported(
                "The server doesn't offer encrypted connections.",
            )),
        }
    }
}

const MAX_PACKET: u32 = 1 << 30;
const UTF8MB4: u8 = 45;

fn hung_up(error: std::io::Error) -> ConnectError {
    ConnectError::unreachable(format!("The server broke off: {error}."))
}

fn no_mysql() -> ConnectError {
    ConnectError::new(
        ConnectErrorKind::Server,
        "What answers there isn't a MySQL or MariaDB server.",
    )
}

fn refused(packet: &[u8]) -> ConnectError {
    let kind = match packets::error_code(packet) {
        // Access denied, in general and for a user the system vouches for.
        1045 | 1698 => ConnectErrorKind::Authentication,
        _ => ConnectErrorKind::Server,
    };
    ConnectError::new(kind, packets::error(packet).message)
}

fn unknown_method(plugin: &AuthPlugin<'_>) -> ConnectError {
    let name = String::from_utf8_lossy(plugin.as_bytes());
    ConnectError::unsupported(format!(
        "The server asks for the login method “{name}”, which isn't supported."
    ))
}

fn method_failed(error: plugins::Error) -> ConnectError {
    ConnectError::new(
        ConnectErrorKind::Server,
        format!("Logging in went wrong: {error}."),
    )
}

/// How long stopping a statement may take before we give up on it.
pub(super) const STOP_TIMEOUT: Duration = crate::runtime::CONNECT_TIMEOUT;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions() {
        let info = server_info("8.4.13-log");
        assert_eq!((info.version.as_str(), info.major), ("8.4.13", 8));
        assert!(!info.capabilities.sequences);
        let info = server_info("11.8.10-MariaDB-ubu2404");
        assert_eq!((info.version.as_str(), info.major), ("11.8.10-MariaDB", 11));
        assert!(info.capabilities.sequences);
        assert_eq!(server_info("").major, 0);
    }

    #[test]
    fn drops_modes_that_change_how_sql_is_read() {
        assert_eq!(
            readable_modes("REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,ANSI,STRICT_ALL_TABLES"),
            "REAL_AS_FLOAT,PIPES_AS_CONCAT,STRICT_ALL_TABLES"
        );
        assert_eq!(readable_modes(""), "");
    }
}
