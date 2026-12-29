use std::{collections::HashMap, net::SocketAddr, path::Path, sync::Arc, time::Duration};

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
    url::FETCH_KEY,
};
use crate::{
    Access, Capabilities, ConnectError, ConnectErrorKind, ConnectionParams, Dialect as _,
    Encryption, Password, QueryError, Question, ServerInfo, TlsMode,
    session::Status,
    transport::{
        BoxIo, Endpoint, Target, Transport,
        tls::{self, Tls},
    },
};

const CUSTOM: tls::Custom = tls::Custom {
    protocol: None,
    folder: None,
};

/// How long stopping a statement may take before we give up on it.
pub(super) const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Everything needed to log in again on the very same server, which is how a
/// statement is stopped.
pub(super) struct Route {
    transport: Arc<dyn Transport>,
    endpoint: Endpoint,
    way_in: WayIn,
}

/// Everything but the stream.
#[derive(Clone)]
struct WayIn {
    /// The name a certificate has to be for.
    host: String,
    /// `None` if the session isn't encrypted. If it is, so is every other
    /// stream that carries the password.
    tls: Option<Tls>,
    user: String,
    password: Option<Password>,
    /// The server itself listens on a socket, even if a tunnel leads there. It
    /// then takes the password as it is.
    is_socket: bool,
    /// Nobody in between can pretend to be the server, or the user accepts
    /// that.
    trusts_key: bool,
    /// What another program wants to speak, if this isn't for us.
    wire: Option<CapabilityFlags>,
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

/// Every server these parameters name, in order.
pub(super) fn targets(params: &ConnectionParams) -> Vec<Target> {
    params
        .hosts()
        .map(|(host, port)| target(host, port))
        .collect()
}

pub(super) async fn connect(
    params: &ConnectionParams,
    access: &Access,
    transport: Arc<dyn Transport>,
) -> Result<MySqlConnection, ConnectError> {
    let entered = enter(params, access, &transport, None).await?;
    let Entered {
        channel,
        agreed,
        route,
        greeting,
    } = entered;
    let status = Arc::new(Status::default());
    let (packets, writer) = channel.split(status.clone());
    let read_only = params.read_only;
    Ok(MySqlConnection::new(
        packets, writer, agreed, route, status, greeting, read_only,
    ))
}

/// The bare stream after the login, for a program that speaks with these
/// capabilities.
pub(super) async fn stream(
    params: &ConnectionParams,
    access: &Access,
    transport: &Arc<dyn Transport>,
    wire: CapabilityFlags,
) -> Result<BoxIo, ConnectError> {
    let entered = enter(params, access, transport, Some(wire)).await?;
    Ok(entered.channel.into_inner().0)
}

/// A stream after the login, for a program that somebody types into.
pub(super) struct Lent {
    pub channel: Channel,
    /// The server's number for the session.
    pub id: u64,
}

/// Like [`stream`], but the session reads SQL the way the server is set up,
/// not the way the editor needs it.
pub(super) async fn lend(
    params: &ConnectionParams,
    access: &Access,
    transport: &Arc<dyn Transport>,
    wire: CapabilityFlags,
) -> Result<Lent, ConnectError> {
    let Entered {
        mut channel,
        greeting,
        ..
    } = enter(params, access, transport, Some(wire)).await?;
    let modes = MySqlDialect.quote_literal(&greeting.modes);
    let sql = format!("set session sql_mode = {modes}");
    execute(&mut channel, &sql)
        .await
        .map_err(|error| ConnectError::new(ConnectErrorKind::Server, error.message))?;
    Ok(Lent {
        channel,
        id: greeting.id,
    })
}

/// Somebody who got in.
struct Entered {
    channel: Channel,
    agreed: Agreed,
    route: Route,
    greeting: Greeting,
}

async fn enter(
    params: &ConnectionParams,
    access: &Access,
    transport: &Arc<dyn Transport>,
    wire: Option<CapabilityFlags>,
) -> Result<Entered, ConnectError> {
    let tls = match params.tls.mode {
        TlsMode::Disable => None,
        // Nothing to read along on this machine, and no name to check.
        _ if params.hosts().all(|(host, _)| is_socket(host)) => None,
        _ => Some(Tls::new(&params.tls, access, CUSTOM).await?),
    };
    let mut failed = None;
    for (host, port) in params.hosts() {
        let door = Door {
            params,
            access,
            transport,
            target: target(host, port),
            wire,
            host,
            tls: tls.as_ref().filter(|_| !is_socket(host)),
        };
        match door.enter().await {
            // Only a host that isn't there makes the next one worth trying.
            Err(error) if error.kind == ConnectErrorKind::Unreachable => failed = Some(error),
            result => return result,
        }
    }
    Err(failed.unwrap_or_else(|| ConnectError::invalid("The connection has no host.")))
}

fn is_socket(host: &str) -> bool {
    host.starts_with('/')
}

fn target(host: &str, port: u16) -> Target {
    match is_socket(host) {
        true => Target::Unix(Path::new(host).to_owned()),
        false => Target::Tcp {
            host: host.to_owned(),
            port,
        },
    }
}

/// One of the hosts, and all it takes to get in.
struct Door<'a> {
    params: &'a ConnectionParams,
    access: &'a Access,
    transport: &'a Arc<dyn Transport>,
    target: Target,
    host: &'a str,
    tls: Option<&'a Tls>,
    wire: Option<CapabilityFlags>,
}

impl Door<'_> {
    /// Asks for the password until it is right or the user gives up.
    async fn enter(&self) -> Result<Entered, ConnectError> {
        let limit = self.params.connect_timeout();
        let user = match self.params.user.is_empty() {
            true => system_user(),
            false => self.params.user.clone(),
        };
        loop {
            let used = self.access.credentials().password.clone();
            let attempt = self.attempt(&user, used.as_ref());
            let error = match self.access.within(limit, attempt).await {
                Some(Ok(connection)) => return Ok(connection),
                Some(Err(error)) => self.explain(error).await,
                None => ConnectError::unreachable(format!(
                    "{} didn't answer within {} seconds.",
                    self.host,
                    limit.unwrap_or_default().as_secs()
                )),
            };
            if error.kind != ConnectErrorKind::Authentication {
                return Err(error);
            }
            let question = Question::Password {
                user: user.clone(),
                refused: used.map(|_| error.message.clone()),
            };
            let password = self.access.ask(question).await.ok_or(error)?;
            self.access.credentials().password = Some(password);
        }
    }

    async fn attempt(
        &self,
        user: &str,
        password: Option<&Password>,
    ) -> Result<Entered, ConnectError> {
        let (endpoint, stream) = self.open().await?;
        let option = self.params.options.get(FETCH_KEY);
        let mut way_in = WayIn {
            host: self.host.to_owned(),
            tls: self.tls.cloned(),
            user: user.to_owned(),
            password: password.cloned(),
            is_socket: is_socket(self.host),
            trusts_key: is_private(&endpoint) || option.is_some_and(|value| value == "true"),
            wire: self.wire,
        };
        let database = &self.params.database;
        let preferred = self.params.tls.mode == TlsMode::Prefer;
        let result = way_in.log_in(Channel::new(stream), database, preferred);
        let (endpoint, login) = match result.await {
            Err(Refusal::Tls(_)) if preferred => {
                way_in.tls = None;
                let (endpoint, stream) = self.open().await?;
                let login = way_in.log_in(Channel::new(stream), database, true);
                (endpoint, login.await?)
            }
            result => (endpoint, result?),
        };
        let Login {
            mut channel,
            agreed,
            encryption,
        } = login;
        let mut greeting = set_up(&mut channel, agreed, self.params.read_only).await?;
        if encryption.is_none() {
            way_in.tls = None;
        }
        greeting.info.encryption = encryption;
        let route = Route {
            transport: self.transport.clone(),
            endpoint,
            way_in,
        };
        Ok(Entered {
            channel,
            agreed,
            route,
            greeting,
        })
    }

    async fn open(&self) -> Result<(Endpoint, BoxIo), ConnectError> {
        self.transport.open(&self.target).await.map_err(|error| {
            let port = match &self.target {
                Target::Tcp { port, .. } => format!(":{port}"),
                Target::Unix(_) => String::new(),
            };
            let error = error.to_string();
            // The number is of no use to anyone.
            let reason = error.split(" (os error").next().unwrap_or(&error);
            ConnectError::unreachable(format!("Couldn't reach {}{port}: {reason}.", self.host))
        })
    }

    /// The transport may know better why a stream ended.
    async fn explain(&self, error: ConnectError) -> ConnectError {
        if error.kind != ConnectErrorKind::Unreachable {
            return error;
        }
        let problem = self.transport.problem().await;
        problem.map_or(error, ConnectError::unreachable)
    }
}

/// Whether the way there is safe from others without encryption.
fn is_private(endpoint: &Endpoint) -> bool {
    match endpoint {
        Endpoint::Unix(_) | Endpoint::Tunnel(_) => true,
        Endpoint::Tcp(SocketAddr::V4(address)) => address.ip().is_loopback(),
        Endpoint::Tcp(SocketAddr::V6(address)) => address.ip().to_canonical().is_loopback(),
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
    /// The `sql_mode` before we changed it.
    modes: String,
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
                       @@session.wait_timeout, @@lower_case_table_names"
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
    let folding = next();

    let readable = MySqlDialect.quote_literal(&readable_modes(&modes));
    execute(channel, &format!("set session sql_mode = {readable}"))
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
        info: ServerInfo {
            exact_table_names: folding == "0",
            full_grouping: modes.contains("ONLY_FULL_GROUP_BY"),
            ..server_info(&version)
        },
        id: id.parse().unwrap_or_default(),
        identity,
        modes,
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
        is_protected: false,
        version: match is_maria {
            true => format!("{number}-MariaDB"),
            false => number.to_owned(),
        },
        major,
        capabilities: Capabilities {
            schemas: true,
            schemas_are_databases: true,
            read_only_sessions: true,
            transactions: true,
            transactional_ddl: false,
            explain: true,
            measured_plans: true,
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
            copy: true,
            roles: true,
            sessions: true,
            monitoring: true,
            statement_statistics: true,
            maintenance: true,
            settings: false,
            value_search: true,
        },
        encryption: None,
        exact_table_names: true,
        full_grouping: false,
    }
}

/// Why somebody didn't get in.
enum Refusal {
    /// The encryption failed. Maybe it goes without.
    Tls(ConnectError),
    Other(ConnectError),
}

impl From<ConnectError> for Refusal {
    fn from(error: ConnectError) -> Self {
        Self::Other(error)
    }
}

impl From<Refusal> for ConnectError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Tls(error) | Refusal::Other(error) => error,
        }
    }
}

struct Login {
    channel: Channel,
    agreed: Agreed,
    encryption: Option<Encryption>,
}

struct Secrets<'a> {
    password: &'a [u8],
    nonce: Vec<u8>,
    is_socket: bool,
    is_encrypted: bool,
}

impl plugins::Context for &Secrets<'_> {
    fn pass(&self) -> &[u8] {
        self.password
    }

    fn is_ipc_transport(&self) -> bool {
        self.is_socket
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
        let login = self.way_in.log_in(Channel::new(stream), "", false).await?;
        Ok((login.channel, login.agreed))
    }
}

impl WayIn {
    /// `may_be_plain` goes on without encryption if the server has none.
    async fn log_in(
        &self,
        mut channel: Channel,
        database: &str,
        may_be_plain: bool,
    ) -> Result<Login, Refusal> {
        let greeting = channel.read().await.map_err(hung_up)?;
        if packets::is_error(&greeting) {
            return Err(refused(&greeting).into());
        }
        if !has_sound_nonce(&greeting) {
            return Err(no_mysql().into());
        }
        let greeting: HandshakePacket<'_> = ParseBuf(&greeting)
            .parse::<HandshakePacket<'_>>(())
            .map(HandshakePacket::into_owned)
            .map_err(|_| no_mysql())?;
        if greeting.protocol_version() != 10 {
            return Err(no_mysql().into());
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
            // For rows in bulk. No file of this computer is ever sent.
            | CapabilityFlags::CLIENT_LOCAL_FILES
            | CapabilityFlags::CLIENT_DEPRECATE_EOF)
            & offered;
        if !capabilities.contains(CapabilityFlags::CLIENT_PROTOCOL_41) {
            return Err(ConnectError::unsupported("This server is too old.").into());
        }
        if let Some(wire) = self.wire {
            const LOGIN: CapabilityFlags = CapabilityFlags::CLIENT_PROTOCOL_41
                .union(CapabilityFlags::CLIENT_SECURE_CONNECTION)
                .union(CapabilityFlags::CLIENT_PLUGIN_AUTH)
                .union(CapabilityFlags::CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA)
                .union(CapabilityFlags::CLIENT_CONNECT_ATTRS);
            capabilities = (wire | LOGIN) & offered;
        }
        let extras = match is_maria && self.wire.is_none() {
            false if is_maria => MariadbCapabilities::empty(),
            true => {
                greeting.mariadb_ext_capabilities()
                    & MariadbCapabilities::MARIADB_CLIENT_EXTENDED_METADATA
            }
            false => {
                capabilities |= CapabilityFlags::CLIENT_LONG_PASSWORD;
                MariadbCapabilities::empty()
            }
        };

        let mut encryption = None;
        let can_encrypt = offered.contains(CapabilityFlags::CLIENT_SSL);
        if self.tls.is_some() && !can_encrypt && !may_be_plain {
            return Err(no_encryption().into());
        }
        if let Some(tls) = self.tls.as_ref().filter(|_| can_encrypt) {
            capabilities |= CapabilityFlags::CLIENT_SSL;
            // The server goes by what it hears first.
            if !database.is_empty() {
                capabilities |= CapabilityFlags::CLIENT_CONNECT_WITH_DB;
            }
            let mut request = Vec::new();
            SslRequest::new(capabilities, MAX_PACKET, UTF8MB4)
                .with_mariadb_capabilities(extras)
                .serialize(&mut request);
            channel.reply(&request).await.map_err(hung_up)?;
            let (stream, sequence) = channel.into_inner();
            let encrypted = tls.encrypt(stream, &self.host).await;
            let encrypted = encrypted.map_err(Refusal::Tls)?;
            channel = Channel::resume(encrypted.stream, sequence);
            encryption = Some(encrypted.encryption);
        }
        let is_encrypted = encryption.is_some();

        let password = self.password.as_ref().map_or("", Password::reveal);
        let mut secrets = Secrets {
            password: password.as_bytes(),
            nonce: greeting.nonce(),
            is_socket: self.is_socket,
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
                Some(0xff) => return Err(refused(&packet).into()),
                Some(1) => {
                    // The server doesn't know the password yet, and wants it.
                    const FULL_LOGIN: &[u8] = &[1, 4];
                    if matches!(method, plugins::AuthProc::CachingSha2Password(_))
                        && packet[..] == *FULL_LOGIN
                    {
                        self.check_key_is_safe(is_encrypted)?;
                    }
                    // Only a key is longer than one byte.
                    let key = match &packet[1..] {
                        [] | [_] => None,
                        key => Some(sound_key(key, password.len()).ok_or_else(broken_key)?),
                    };
                    let said = key.as_deref().unwrap_or(&packet[1..]);
                    method.run(&secrets, said).map_err(method_failed)?
                }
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
                    let is_safe = self.is_socket || is_encrypted;
                    if plugin == AuthPlugin::MysqlClearPassword && !is_safe {
                        return Err(ConnectError::new(
                            ConnectErrorKind::Untrusted,
                            "The server wants the password in plain text, which needs an \
                             encrypted connection.",
                        )
                        .into());
                    }
                    if plugin == AuthPlugin::MysqlOldPassword {
                        return Err(unknown_method(&plugin).into());
                    }
                    if plugin == AuthPlugin::Sha256Password && !password.is_empty() {
                        self.check_key_is_safe(is_encrypted)?;
                    }
                    method = plugin.init().map_err(|_| unknown_method(&plugin))?;
                    secrets.nonce = request.plugin_data().to_vec();
                    method
                        .run(&secrets, &secrets.nonce)
                        .map_err(method_failed)?
                }
                Some(0xfe) => return Err(unknown_method(&AuthPlugin::MysqlOldPassword).into()),
                _ => return Err(no_mysql().into()),
            };
            if let Some(data) = answer.data() {
                channel.reply(data).await.map_err(hung_up)?;
            }
        }
        let agreed = Agreed {
            old_ends: !capabilities.contains(CapabilityFlags::CLIENT_DEPRECATE_EOF),
            extended: extras.contains(MariadbCapabilities::MARIADB_CLIENT_EXTENDED_METADATA),
        };
        Ok(Login {
            channel,
            agreed,
            encryption,
        })
    }

    /// Without encryption, the password goes out encrypted with a key that the
    /// server sends along. Nothing proves that the key is the server's, so
    /// somebody in between could send their own and read the password.
    fn check_key_is_safe(&self, is_encrypted: bool) -> Result<(), ConnectError> {
        if is_encrypted || self.is_socket || self.trusts_key {
            return Ok(());
        }
        Err(ConnectError::new(
            ConnectErrorKind::Untrusted,
            "The password wasn't sent, because this connection isn't encrypted and somebody in \
             between could learn it. Turn on encryption on the server, or connect through SSH. \
             If you trust the network, allow “Send password without encryption” in the \
             connection's settings.",
        ))
    }
}

const MAX_PACKET: u32 = 1 << 30;
const UTF8MB4: u8 = 45;

/// A greeting says how long its nonce is, in the twenty-first byte behind the
/// version. The parser can't count with a length above 127, and no server
/// has one.
fn has_sound_nonce(greeting: &[u8]) -> bool {
    let version = greeting.get(1..).unwrap_or_default();
    let end = version.iter().position(|byte| *byte == 0);
    let length = end.and_then(|end| version.get(end + 21));
    length.is_none_or(|length| *length < 0x80)
}

/// The key a server sends to encrypt the password with, written anew. The
/// login methods panic over a key that is broken, or too short for a password
/// of this length, so it is read here first, and they only get what was
/// understood.
fn sound_key(pem: &[u8], password: usize) -> Option<Vec<u8>> {
    use pkcs8::{
        der::{Decode as _, Document, Reader as _, SliceReader, asn1::UintRef, pem::LineEnding},
        spki::SubjectPublicKeyInfoRef,
    };
    /// The bytes a key must have at least. No server makes one this short.
    const SHORTEST: usize = 64;
    /// What the padding takes besides the password and the zero at its end,
    /// with a little to spare.
    const PADDING: usize = 45;
    let text = std::str::from_utf8(pem).ok()?;
    let text = text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0');
    let (label, document) = Document::from_pem(text).ok()?;
    let (label, numbers) = match label {
        "PUBLIC KEY" => {
            let info = SubjectPublicKeyInfoRef::try_from(document.as_bytes()).ok()?;
            ("PUBLIC KEY", info.subject_public_key.as_bytes()?)
        }
        // The same without saying what kind of key it is.
        "RSA PUBLIC KEY" => ("RSA PUBLIC KEY", document.as_bytes()),
        _ => return None,
    };
    let mut reader = SliceReader::new(numbers).ok()?;
    let read = reader.sequence(|numbers| {
        let modulus = UintRef::decode(numbers)?;
        UintRef::decode(numbers)?;
        Ok(modulus)
    });
    let modulus = reader.finish(read.ok()?).ok()?;
    if modulus.as_bytes().len() < SHORTEST.max(password + PADDING) {
        return None;
    }
    let pem = document.to_pem(label, LineEnding::LF).ok()?;
    Some(pem.into_bytes())
}

fn broken_key() -> ConnectError {
    ConnectError::new(
        ConnectErrorKind::Server,
        "Logging in went wrong: the server's key for the password can't be read.",
    )
}

fn no_encryption() -> ConnectError {
    ConnectError::new(
        ConnectErrorKind::Server,
        "The server doesn't support encryption, but this connection asks for it.",
    )
}

fn hung_up(error: std::io::Error) -> ConnectError {
    // A server that doesn't like the client's certificate says so only after
    // the handshake.
    let cause = error.get_ref().and_then(|cause| cause.downcast_ref());
    if let Some(cause) = cause {
        return tls::describe(cause, "the server");
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::noise::{Dice, damage, each_seed};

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

    /// Plays a server without encryption, which wants the password with this
    /// method. The login ends when it has said everything.
    async fn meet(method: &str, trusts_key: bool) -> (ConnectError, Vec<u8>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let way_in = WayIn {
            host: "db.example.com".into(),
            tls: None,
            user: "me".into(),
            password: Some(Password::new("hunter2")),
            is_socket: false,
            trusts_key,
            wire: None,
        };
        let packet = |sequence: u8, body: &[u8]| {
            let length = u8::try_from(body.len()).unwrap();
            [&[length, 0, 0, sequence], body].concat()
        };
        let mut greeting = b"\x0a8.4.0\0\x01\0\0\x0012345678\0".to_vec();
        // Every capability except encryption and compression.
        greeting.extend(0xf7df_u16.to_le_bytes());
        greeting.extend([45, 2, 0]);
        greeting.extend(0x01ff_u16.to_le_bytes());
        greeting.extend([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        greeting.extend(b"123456789012\0mysql_native_password\0");
        let serve = async move {
            server.write_all(&packet(0, &greeting)).await.unwrap();
            let mut said = Vec::with_capacity(4096);
            server.read_buf(&mut said).await.unwrap();
            let switch = format!("\u{fe}{method}\012345678901234567890\0");
            let switch: Vec<u8> = switch.chars().map(|c| c as u8).collect();
            server.write_all(&packet(2, &switch)).await.unwrap();
            said.clear();
            if method == "caching_sha2_password" {
                server.read_buf(&mut said).await.unwrap();
                said.clear();
                server.write_all(&packet(4, &[1, 4])).await.unwrap();
            }
            server.shutdown().await.unwrap();
            server.read_to_end(&mut said).await.unwrap();
            said
        };
        let login = async {
            let login = way_in.log_in(Channel::new(Box::new(client)), "", true);
            let error = login.await.err().unwrap();
            ConnectError::from(error)
        };
        tokio::join!(login, serve)
    }

    /// What a server can say while somebody logs in, in any order.
    fn greetings(dice: &mut Dice) -> (Vec<Vec<u8>>, usize, bool, bool) {
        const METHODS: [&str; 9] = [
            "mysql_native_password",
            "caching_sha2_password",
            "sha256_password",
            "mysql_clear_password",
            "client_ed25519",
            "mysql_old_password",
            "auth_socket",
            "dialog",
            "",
        ];
        let mut greeting = b"\x0a8.4.0\0\x01\0\0\x0012345678\0".to_vec();
        let capabilities = match dice.one_in(3) {
            true => dice.next() as u32,
            // Every capability except encryption and compression.
            false => 0x01ff_f7df,
        };
        greeting.extend((capabilities as u16).to_le_bytes());
        greeting.extend([45, 2, 0]);
        greeting.extend(((capabilities >> 16) as u16).to_le_bytes());
        greeting.extend([
            *dice.pick(&[21, 21, 21, 0, 8, 255]),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]);
        // Mostly as long as it should be.
        let mut missing = || match dice.one_in(5) {
            true => dice.below(13),
            false => 0,
        };
        let (first, second) = (12 - missing(), missing());
        greeting.extend(&b"123456789012"[..first]);
        greeting.push(0);
        let known = 2 + dice.below(8);
        greeting.extend(dice.pick(&METHODS[..known]).as_bytes());
        greeting.push(0);
        let mut packets = vec![greeting];
        let key = *dice.pick(&[KEY, KEY, SHORT_KEY, OLD_KEY]);
        let key = [&[1][..], key.as_bytes()].concat();
        let done = vec![0, 0, 0, 2, 0, 0, 0];
        let switch = |method: &str| {
            let mut switch = vec![0xfe];
            switch.extend(method.as_bytes());
            switch.push(0);
            let whole = match method {
                "client_ed25519" => 32,
                _ => 20,
            };
            switch.extend(&b"12345678901234567890123456789012"[..whole - second]);
            switch.push(0);
            switch
        };
        // Half of the time in an order that makes sense.
        match dice.below(8) {
            0 => packets.extend([switch("caching_sha2_password"), vec![1, 3], done]),
            1 => packets.extend([switch("caching_sha2_password"), vec![1, 4], key, done]),
            2 => packets.extend([switch("sha256_password"), key, done]),
            3 => packets.extend([switch(dice.pick(&METHODS)), done]),
            _ => {
                for _ in 0..dice.below(5) {
                    packets.push(match dice.below(8) {
                        0 => vec![1, 4],
                        1 => vec![1, 3],
                        2 => key.clone(),
                        3 => [&[1][..], &dice.bytes(40)].concat(),
                        4 => vec![0xfe],
                        5 => b"\xff\x15\x04#28000Access denied".to_vec(),
                        6 => done.clone(),
                        _ => switch(dice.pick(&METHODS)),
                    });
                }
            }
        }
        for _ in 0..dice.below(2) * dice.below(3) {
            let at = dice.below(packets.len());
            damage(dice, &mut packets[at]);
        }
        let password = match dice.one_in(3) {
            true => dice.below(300),
            false => 7,
        };
        (packets, password, dice.one_in(2), dice.one_in(4))
    }

    /// Made for these tests.
    const KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
        MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEApp6Iby/un532DSr5Erua\n\
        Hxb2NIowwlI5iUn7XKVkgKwlPdCxcfBakegKo2tVzgPsngf3ZQgXQ41et66o3oHY\n\
        nTTRwyAerJJo2S1bt9E23oVEeRhg0dHYoHS9QVoTBMHiTXq9YusQoiDi4IgaU8tX\n\
        VcxMex6XFo5nUC72nc6pcH2yzBX3yGV1/6uZo40fYufnAxvy+GBhrijn859K0f3d\n\
        y1DPDXSGlgsgTAD2WbjXitE3mpdcBVosQPodtTZ9Cg0DadVQoGCT+Pkt6JhzCiWz\n\
        QarPPVvGg9VmTU0dgzKpvR0lPSf48lRtdKto0xxvdCuGmB7GOoJvlJQvLZ3Mtd9p\n\
        uQIDAQAB\n\
        -----END PUBLIC KEY-----\n";

    /// Of 512 bits, the shortest that is taken.
    const SHORT_KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
        MFwwDQYJKoZIhvcNAQEBBQADSwAwSAJBAPiwKCANJdtTk+lampD1VbHsNBCu5o1K\n\
        Zzw3fhzhg+0rG7UNpb9pE3Z2OiJU/PzDbqAk9jMP4UoJM/B5VMbAKvECAwEAAQ==\n\
        -----END PUBLIC KEY-----\n";
    /// The same kind in the older form.
    const OLD_KEY: &str = "-----BEGIN RSA PUBLIC KEY-----\n\
        MEgCQQCtLCTrPzsb14f/WujkuyBKF4zP/8oy2E2n98OGVIyeEnDBBTQsUEe174uE\n\
        UG3Rc52xrsictpwcC+9C+pBJtK3dAgMBAAE=\n\
        -----END RSA PUBLIC KEY-----\n";

    #[test]
    fn only_a_whole_key_gets_to_the_login_methods() {
        for key in [KEY, SHORT_KEY, OLD_KEY] {
            let sound = sound_key(key.as_bytes(), 7).unwrap();
            assert_eq!(sound_key(&sound, 7).as_deref(), Some(&sound[..]));
            assert_eq!(String::from_utf8_lossy(&sound).trim(), key.trim());
        }
        // Cut inside of a number, which is where the methods panic.
        let cut = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIB\n\
                   -----END PUBLIC KEY-----\n";
        // A key of 64 bits, which leaves no room for anything.
        let tiny = "-----BEGIN PUBLIC KEY-----\n\
                    MCQwDQYJKoZIhvcNAQEBBQADEwAwEAIJAMLUjE8QjeO5AgMBAAE=\n\
                    -----END PUBLIC KEY-----\n";
        let other = KEY.replace("PUBLIC KEY", "PRIVATE KEY");
        let mixed = KEY.replace("PUBLIC KEY", "RSA PUBLIC KEY");
        for broken in ["", "key", cut, tiny, &other, &mixed, &KEY[..KEY.len() / 2]] {
            assert_eq!(sound_key(broken.as_bytes(), 7), None, "{broken}");
        }
        for at in 0..KEY.len() {
            let mut damaged = KEY.as_bytes().to_vec();
            damaged[at] = b'\t';
            sound_key(&damaged, 7);
            sound_key(&damaged[..at], 7);
        }
    }

    /// The methods also panic when the password and its padding are exactly
    /// as long as the key.
    #[test]
    fn a_key_must_have_room_for_the_password() {
        assert!(sound_key(SHORT_KEY.as_bytes(), 19).is_some());
        assert!(sound_key(SHORT_KEY.as_bytes(), 20).is_none());
        assert!(sound_key(KEY.as_bytes(), 211).is_some());
        assert!(sound_key(KEY.as_bytes(), 212).is_none());
    }

    #[test]
    fn a_nonce_of_a_length_that_cannot_be_is_refused() {
        let mut greeting = b"\x0a8.4.0\0\x01\0\0\x0012345678\0".to_vec();
        greeting.extend([0xdf, 0xf7, 45, 2, 0, 0xff, 0x01]);
        assert!(has_sound_nonce(&greeting));
        greeting.extend([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(has_sound_nonce(&greeting));
        let length = greeting.len() - 11;
        for (said, is_sound) in [(0, true), (127, true), (128, false), (135, false)] {
            greeting[length] = said;
            assert_eq!(has_sound_nonce(&greeting), is_sound, "{said}");
        }
        assert!(has_sound_nonce(b"") && has_sound_nonce(b"\x0a8.4.0"));
    }

    #[test]
    fn a_server_that_talks_nonsense_is_left() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        each_seed(
            1500,
            greetings,
            |(packets, password, trusts_key, is_socket)| {
                let way_in = WayIn {
                    host: "db.example.com".into(),
                    tls: None,
                    user: "me".into(),
                    password: Some(Password::new("p".repeat(*password))),
                    is_socket: *is_socket,
                    trusts_key: *trusts_key,
                    wire: None,
                };
                // Everything the server says fits into the pipe, so it need not
                // wait for answers.
                let (client, mut server) = tokio::io::duplex(1 << 16);
                let serve = async move {
                    for (sequence, packet) in packets.iter().enumerate() {
                        let mut framed = (packet.len() as u32).to_le_bytes()[..3].to_vec();
                        framed.push(sequence as u8 * 2);
                        framed.extend(packet);
                        server.write_all(&framed).await.unwrap();
                    }
                    server.shutdown().await.unwrap();
                    let _ = server.read_to_end(&mut Vec::new()).await;
                };
                let login = async {
                    let login = way_in.log_in(Channel::new(Box::new(client)), "shop", true);
                    let ended = tokio::time::timeout(Duration::from_secs(20), login).await;
                    drop(ended.expect("the login doesn't end"));
                };
                runtime.block_on(async { tokio::join!(login, serve) });
            },
        );
    }

    #[tokio::test]
    async fn a_key_that_anyone_could_have_sent_gets_no_password() {
        for (method, asks) in [
            ("caching_sha2_password", [1, 0, 0, 5, 2]),
            ("sha256_password", [1, 0, 0, 3, 1]),
        ] {
            let (error, said) = meet(method, false).await;
            assert_eq!(error.kind, ConnectErrorKind::Untrusted, "{error}");
            assert!(error.message.contains("connect through SSH"), "{error}");
            // Not even the question for the key.
            assert!(said.is_empty(), "{method}: {said:?}");
            let (error, said) = meet(method, true).await;
            assert_eq!(error.kind, ConnectErrorKind::Unreachable, "{error}");
            assert_eq!(said, asks, "{method}");
        }
        let (error, said) = meet("mysql_clear_password", true).await;
        assert_eq!(error.kind, ConnectErrorKind::Untrusted, "{error}");
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn knows_what_nobody_can_listen_to() {
        let tcp = |address: &str| Endpoint::Tcp(address.parse().unwrap());
        assert!(is_private(&tcp("127.0.0.1:1")) && is_private(&tcp("[::1]:1")));
        assert!(is_private(&tcp("[::ffff:127.0.0.1]:1")));
        assert!(is_private(&Endpoint::Tunnel("/tmp/a".into())));
        assert!(!is_private(&tcp("192.168.0.2:1")) && !is_private(&tcp("[2001:db8::1]:1")));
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
