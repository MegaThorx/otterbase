use std::{
    io,
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio_postgres::{
    AsyncMessage, Client, Config, Connection,
    config::{self, SslMode, SslNegotiation},
    error::SqlState,
    tls::{ChannelBinding, TlsConnect, TlsStream},
};

use super::{
    run::{PgConnection, describe},
    tap::Tap,
    url::{APPLICATION_NAME, CHANNEL_BINDING, OPTIONS, SSL_NEGOTIATION},
};
use crate::{
    Access, Capabilities, ConnectError, ConnectErrorKind, ConnectionParams, Encryption, Notice,
    Password, Question, ServerInfo, TlsMode,
    session::Status,
    transport::{
        self, BoxIo, Endpoint, Target, Transport,
        tls::{self, Tls},
    },
};

const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);
const CUSTOM: tls::Custom = tls::Custom {
    protocol: Some(b"postgresql"),
    folder: Some(".postgresql"),
};

/// How a session reached its server, to go the same way again for a cancel
/// request.
pub(super) struct Route {
    transport: Arc<dyn Transport>,
    endpoint: Endpoint,
    /// The name a certificate has to be for.
    host: String,
    /// `None` if the session isn't encrypted.
    tls: Option<Tls>,
    /// Whether encryption starts without asking for it first.
    direct: bool,
}

impl Route {
    async fn reopen(&self) -> Result<BoxIo, ConnectError> {
        let stream = self.transport.reopen(&self.endpoint).await;
        let mut stream = stream.map_err(|error| ConnectError::unreachable(error.to_string()))?;
        let Some(tls) = &self.tls else {
            return Ok(stream);
        };
        // A request that could be read on the way would let others cancel too,
        // so it is never sent any other way than the session.
        if !self.direct && !offers_encryption(&mut stream).await? {
            return Err(no_encryption());
        }
        Ok(tls.encrypt(stream, &self.host).await?.stream)
    }
}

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
) -> Result<PgConnection, ConnectError> {
    let tls = match params.tls.mode {
        TlsMode::Disable => None,
        // Nothing to read along on this machine, and no name to check.
        _ if params.hosts().all(|(host, _)| is_socket(host)) => None,
        _ => Some(Tls::new(&params.tls, access, CUSTOM).await?),
    };
    let direct = params
        .options
        .get(SSL_NEGOTIATION)
        .is_some_and(|value| value == "direct");
    if direct && matches!(params.tls.mode, TlsMode::Disable | TlsMode::Prefer) {
        return Err(ConnectError::invalid(
            "sslnegotiation=direct needs an encryption mode that is at least “Require”.",
        ));
    }
    let mut failed = None;
    for (host, port) in params.hosts() {
        let door = Door {
            params,
            access,
            transport: &transport,
            target: target(host, port),
            host,
            tls: tls.as_ref().filter(|_| !is_socket(host)),
            direct,
        };
        match door.enter().await {
            // Only a host that isn't there makes the next one worth trying.
            Err(error) if error.kind == ConnectErrorKind::Unreachable => failed = Some(error),
            result => return result,
        }
    }
    Err(failed.unwrap_or_else(|| ConnectError::invalid("The connection has no host.")))
}

/// The way to the server for another program, up to where it logs in.
pub(super) struct Way {
    params: ConnectionParams,
    transport: Arc<dyn Transport>,
    /// `None` if the sessions of the connection aren't encrypted either.
    tls: Option<Tls>,
}

impl Way {
    pub async fn new(
        params: ConnectionParams,
        access: &Access,
        transport: Arc<dyn Transport>,
        encrypted: bool,
    ) -> Result<Self, ConnectError> {
        let tls = match encrypted {
            true => Some(Tls::new(&params.tls, access, CUSTOM).await?),
            false => None,
        };
        Ok(Self {
            params,
            transport,
            tls,
        })
    }

    pub async fn open(&self) -> Result<BoxIo, ConnectError> {
        self.transport.prepare().await?;
        let mut failed = ConnectError::invalid("The connection has no host.");
        for (host, port) in self.params.hosts() {
            let open = self.open_host(host, port);
            let limit = self.params.connect_timeout().unwrap_or(Duration::MAX);
            match tokio::time::timeout(limit, open).await {
                Ok(Err(error)) if error.kind == ConnectErrorKind::Unreachable => failed = error,
                Ok(result) => return result,
                Err(_) => failed = ConnectError::unreachable(format!("{host} didn't answer.")),
            }
        }
        Err(failed)
    }

    async fn open_host(&self, host: &str, port: u16) -> Result<BoxIo, ConnectError> {
        let opened = self.transport.open(&target(host, port)).await;
        let (_, mut stream) = opened.map_err(|error| {
            ConnectError::unreachable(format!("Couldn't reach {host}: {error}."))
        })?;
        let Some(tls) = self.tls.as_ref().filter(|_| !is_socket(host)) else {
            return Ok(stream);
        };
        let option = self.params.options.get(SSL_NEGOTIATION);
        let direct = option.is_some_and(|value| value == "direct");
        if !direct && !offers_encryption(&mut stream).await? {
            return Err(no_encryption());
        }
        Ok(tls.encrypt(stream, host).await?.stream)
    }
}

/// On Windows such a path starts with a drive.
fn is_socket(host: &str) -> bool {
    host.starts_with('/') || Path::new(host).is_absolute()
}

fn target(host: &str, port: u16) -> Target {
    match is_socket(host) {
        true => Target::Unix(Path::new(host).join(format!(".s.PGSQL.{port}"))),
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
    direct: bool,
}

impl Door<'_> {
    /// Asks for the password until it is right or the user gives up.
    async fn enter(&self) -> Result<PgConnection, ConnectError> {
        let limit = self.params.connect_timeout();
        loop {
            let used = self.access.credentials().password.clone();
            let attempt = self.access.within(limit, self.attempt(used.as_ref()));
            let error = match attempt.await {
                Some(Ok(connection)) => return Ok(connection),
                Some(Err(error)) => error,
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
                user: self.params.user.clone(),
                refused: used.map(|_| error.message.clone()),
            };
            let password = self.access.ask(question).await.ok_or(error)?;
            self.access.credentials().password = Some(password);
        }
    }

    async fn attempt(&self, password: Option<&Password>) -> Result<PgConnection, ConnectError> {
        let Some(tls) = self.tls else {
            return self.log_in(self.open().await?, None, password).await;
        };
        let preferred = self.params.tls.mode == TlsMode::Prefer;
        let (endpoint, mut stream) = self.open().await?;
        if !self.direct {
            match offers_encryption(&mut stream).await {
                Ok(true) => {}
                Ok(false) if preferred => {
                    return self.log_in((endpoint, stream), None, password).await;
                }
                Ok(false) => return Err(no_encryption()),
                Err(error) => return Err(self.explain(error).await),
            }
        }
        let encrypted = match tls.encrypt(stream, self.host).await {
            Ok(encrypted) => encrypted,
            Err(_) if preferred => {
                return self.log_in(self.open().await?, None, password).await;
            }
            Err(error) => return Err(error),
        };
        let with = Some((tls, encrypted.encryption, encrypted.binding));
        let result = self.log_in((endpoint, encrypted.stream), with, password);
        match result.await {
            // The server's rules may only allow this user without encryption.
            Err(error) if preferred && error.kind == ConnectErrorKind::Refused => {
                let plain = self.log_in(self.open().await?, None, password).await;
                plain.map_err(|_| error)
            }
            result => result,
        }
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

    async fn log_in(
        &self,
        (endpoint, stream): (Endpoint, BoxIo),
        encrypted: Option<(&Tls, Encryption, Option<Vec<u8>>)>,
        password: Option<&Password>,
    ) -> Result<PgConnection, ConnectError> {
        let mut config = config(self.params, password);
        let (tls, encryption, binding) = match encrypted {
            Some((tls, encryption, binding)) => {
                // The stream is encrypted already. This is only how
                // `tokio-postgres` learns what a login can be bound to.
                config.ssl_mode(SslMode::Require);
                config.ssl_negotiation(SslNegotiation::Direct);
                (Some(tls.clone()), Some(encryption), binding)
            }
            None => (None, None, None),
        };
        let status = Arc::new(Status::default());
        let (tap, notes) = Tap::new(stream, status.clone());
        let result = config.connect_raw(tap, Bound(binding)).await;
        let (client, connection) = match result {
            Ok(connected) => connected,
            Err(error) => return Err(self.explain(connect_error(&error, self.host)).await),
        };
        let route = Route {
            transport: self.transport.clone(),
            endpoint,
            host: self.host.to_owned(),
            tls,
            direct: self.direct,
        };
        let mut server = server_info(&connection);
        server.encryption = encryption;
        let notices = follow(connection, status.clone());
        Ok(PgConnection::new(
            client, route, status, notes, notices, server,
        ))
    }
}

fn no_encryption() -> ConnectError {
    ConnectError::new(
        ConnectErrorKind::Server,
        "The server doesn't support encryption, but this connection asks for it.",
    )
}

/// Asks the server whether it can encrypt. If so, the next bytes are those of
/// the handshake.
async fn offers_encryption(stream: &mut BoxIo) -> Result<bool, ConnectError> {
    let lost = |error: io::Error| {
        ConnectError::unreachable(match error.kind() {
            io::ErrorKind::UnexpectedEof => "The server closed the connection.".to_owned(),
            _ => format!("The connection broke off: {error}."),
        })
    };
    // An `SSLRequest`: its length, and a number no protocol version has.
    let mut request = [0; 8];
    request[..4].copy_from_slice(&8_u32.to_be_bytes());
    request[4..].copy_from_slice(&80_877_103_u32.to_be_bytes());
    stream.write_all(&request).await.map_err(lost)?;
    stream.flush().await.map_err(lost)?;
    // Not a byte more: anything after it that isn't encrypted would have been
    // put there by someone else.
    match stream.read_u8().await.map_err(lost)? {
        b'S' => Ok(true),
        b'N' => Ok(false),
        _ => Err(ConnectError::new(
            ConnectErrorKind::Server,
            "The server doesn't answer like a Postgres server.",
        )),
    }
}

/// Tells `tokio-postgres` about encryption it didn't set up itself.
struct Bound(Option<Vec<u8>>);

struct BoundStream<S> {
    stream: S,
    binding: Option<Vec<u8>>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsConnect<S> for Bound {
    type Stream = BoundStream<S>;
    type Error = io::Error;
    type Future = std::future::Ready<Result<Self::Stream, Self::Error>>;

    fn connect(self, stream: S) -> Self::Future {
        std::future::ready(Ok(BoundStream {
            stream,
            binding: self.0,
        }))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for BoundStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        match &self.binding {
            Some(binding) => ChannelBinding::tls_server_end_point(binding.clone()),
            None => ChannelBinding::none(),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for BoundStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for BoundStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

fn config(params: &ConnectionParams, password: Option<&Password>) -> Config {
    let mut config = Config::new();
    config.ssl_mode(SslMode::Disable);
    let option = |key: &str| params.options.get(key).map(String::as_str);
    config.application_name(option(APPLICATION_NAME).unwrap_or("Otterbase"));
    if !params.user.is_empty() {
        config.user(&params.user);
    }
    if !params.database.is_empty() {
        config.dbname(&params.database);
    }
    if let Some(password) = password {
        config.password(password.reveal());
    }
    config.channel_binding(match option(CHANNEL_BINDING) {
        Some("require") => config::ChannelBinding::Require,
        Some("disable") => config::ChannelBinding::Disable,
        _ => config::ChannelBinding::Prefer,
    });
    let mut options = option(OPTIONS).unwrap_or_default().to_owned();
    if params.read_only {
        // As a startup option it is also what `reset all` goes back to. It
        // comes last, so it wins over what the user's options say.
        options.push_str(" -c default_transaction_read_only=on");
    }
    if !options.is_empty() {
        config.options(options.trim_start());
    }
    config
}

fn connect_error(error: &tokio_postgres::Error, host: &str) -> ConnectError {
    if let Some(cause) = tls_error(error) {
        return tls::describe(cause, host);
    }
    let message = describe(error).message;
    let kind = match error.code() {
        Some(code) if *code == SqlState::INVALID_PASSWORD => ConnectErrorKind::Authentication,
        Some(code) if *code == SqlState::INVALID_AUTHORIZATION_SPECIFICATION => {
            ConnectErrorKind::Refused
        }
        Some(_) => ConnectErrorKind::Server,
        // The only problems found before the server says anything.
        None if message.contains("password missing") => {
            return ConnectError::new(
                ConnectErrorKind::Authentication,
                "The server asks for a password.",
            );
        }
        None if message.contains("channel binding") => {
            return ConnectError::new(
                ConnectErrorKind::Untrusted,
                "The server's login can't be tied to the encryption, but channel_binding=require \
                 asks for it.",
            );
        }
        None => ConnectErrorKind::Unreachable,
    };
    ConnectError::new(kind, message)
}

/// A server that doesn't like the client's certificate says so only after the
/// handshake, so the error comes from deep inside the stream.
fn tls_error(error: &tokio_postgres::Error) -> Option<&rustls::Error> {
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<io::Error>() {
            return io.get_ref()?.downcast_ref();
        }
        source = cause.source();
    }
    None
}

fn server_info(connection: &Connection<Tap, BoundStream<Tap>>) -> ServerInfo {
    let version = connection.parameter("server_version").unwrap_or_default();
    // Some builds add their own name, as in `16.4 (Debian 16.4-1)`.
    let version = version.split_whitespace().next().unwrap_or_default();
    let major = version
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|major| major.parse().ok())
        .unwrap_or_default();
    ServerInfo {
        is_protected: false,
        version: version.to_owned(),
        major,
        capabilities: Capabilities {
            schemas: true,
            schemas_are_databases: false,
            read_only_sessions: true,
            transactions: true,
            transactional_ddl: true,
            explain: true,
            measured_plans: true,
            materialized_views: true,
            partitions: major >= 10,
            functions: true,
            procedures: major >= 11,
            triggers: true,
            sequences: true,
            enums: true,
            domains: true,
            extensions: true,
            row_policies: true,
            roles: true,
            copy: true,
            sessions: true,
            monitoring: true,
            statement_statistics: true,
            maintenance: true,
            settings: false,
            value_search: true,
        },
        encryption: None,
        exact_table_names: true,
        full_grouping: true,
    }
}

/// Keeps the connection going for as long as it lives, and passes on what the
/// server says in between.
fn follow(
    mut connection: Connection<Tap, BoundStream<Tap>>,
    status: Arc<Status>,
) -> async_channel::Receiver<Notice> {
    // If nobody reads them, for example in a loop that raises thousands, the
    // newest ones are dropped.
    let (tx, rx) = async_channel::bounded(1_000);
    tokio::spawn(async move {
        while let Some(Ok(message)) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
            if let AsyncMessage::Notice(notice) = message {
                let _ = tx.try_send(Notice {
                    severity: notice.severity().to_owned(),
                    message: notice.message().to_owned(),
                });
            }
        }
        status.set_closed();
    });
    rx
}

pub(super) async fn cancel(client: &Client, route: &Route) {
    let token = client.cancel_token();
    let request = async {
        let stream = transport::WaitForHangup(route.reopen().await.ok()?);
        token.cancel_query_raw(stream, Bound(None)).await.ok()
    };
    // If this fails the connection is gone too, and the query reports it.
    let _ = tokio::time::timeout(CANCEL_TIMEOUT, request).await;
}
