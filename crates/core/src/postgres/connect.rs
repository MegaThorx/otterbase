use std::{path::Path, sync::Arc};

use tokio_postgres::{
    AsyncMessage, Client, Config, Connection, NoTls, config::SslMode, error::SqlState,
    tls::NoTlsStream,
};

use super::{
    run::{PgConnection, describe},
    tap::Tap,
    url::{APPLICATION_NAME, OPTIONS},
};
use crate::{
    Capabilities, ConnectError, ConnectErrorKind, ConnectionParams, Credentials, Notice,
    ServerInfo, TlsMode, TlsSettings,
    session::Status,
    transport::{self, BoxIo, Endpoint, Target, Transport, tls},
};

/// How a session reached its server, to go the same way again for a cancel
/// request.
pub(super) struct Route {
    transport: Arc<dyn Transport>,
    endpoint: Endpoint,
    /// The name a certificate has to be for.
    host: String,
    tls: TlsSettings,
}

impl Route {
    pub async fn reopen(&self) -> Result<BoxIo, ConnectError> {
        let stream = self.transport.reopen(&self.endpoint).await;
        let stream = stream.map_err(|error| ConnectError::unreachable(error.to_string()))?;
        secure(stream, &self.host, &self.tls).await
    }
}

pub(super) async fn connect(
    params: &ConnectionParams,
    credentials: &Credentials,
) -> Result<PgConnection, ConnectError> {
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
    };
    let stream = secure(stream, &route.host, &route.tls).await?;

    let status = Arc::new(Status::default());
    let (tap, notes) = Tap::new(stream, status.clone());
    let (client, connection) = config(params, credentials)
        .connect_raw(tap, NoTls)
        .await
        .map_err(connect_error)?;
    let server = server_info(&connection);
    let notices = follow(connection, status.clone());
    Ok(PgConnection::new(
        client, route, status, notes, notices, server,
    ))
}

fn target(host: &str, port: u16) -> Target {
    match host.starts_with('/') {
        true => Target::Unix(Path::new(host).join(format!(".s.PGSQL.{port}"))),
        false => Target::Tcp {
            host: host.to_owned(),
            port,
        },
    }
}

/// Negotiates encryption as the settings ask for. The result carries the plain
/// Postgres protocol, so `tokio-postgres` is always told not to encrypt.
///
/// Once [`tls::encrypt`] works, this is the place to send the server an
/// `SSLRequest` and to read its one-byte answer first.
async fn secure(stream: BoxIo, host: &str, settings: &TlsSettings) -> Result<BoxIo, ConnectError> {
    match settings.mode {
        TlsMode::Disable => Ok(stream),
        TlsMode::Prefer if !tls::AVAILABLE => Ok(stream),
        _ => tls::encrypt(stream, host, settings).await,
    }
}

fn config(params: &ConnectionParams, credentials: &Credentials) -> Config {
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
    if let Some(password) = &credentials.password {
        config.password(password.reveal());
    }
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

fn connect_error(error: tokio_postgres::Error) -> ConnectError {
    let refused = [
        SqlState::INVALID_PASSWORD,
        SqlState::INVALID_AUTHORIZATION_SPECIFICATION,
    ];
    let mut message = describe(&error).message;
    let kind = match error.code() {
        Some(code) if refused.contains(code) => ConnectErrorKind::Authentication,
        Some(_) => ConnectErrorKind::Server,
        // The only problem found before the server answers is a missing password.
        None if message.contains("password missing") => {
            message = "The server asks for a password.".into();
            ConnectErrorKind::Authentication
        }
        None => ConnectErrorKind::Unreachable,
    };
    ConnectError::new(kind, message)
}

fn server_info(connection: &Connection<Tap, NoTlsStream>) -> ServerInfo {
    let version = connection.parameter("server_version").unwrap_or_default();
    // Some builds add their own name, as in `16.4 (Debian 16.4-1)`.
    let version = version.split_whitespace().next().unwrap_or_default();
    let major = version
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|major| major.parse().ok())
        .unwrap_or_default();
    ServerInfo {
        version: version.to_owned(),
        major,
        capabilities: Capabilities {
            schemas: true,
            read_only_sessions: true,
            transactions: true,
            transactional_ddl: true,
            explain: true,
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
        },
    }
}

/// Keeps the connection going for as long as it lives, and passes on what the
/// server says in between.
fn follow(
    mut connection: Connection<Tap, NoTlsStream>,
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
        token.cancel_query_raw(stream, NoTls).await.ok()
    };
    // If this fails the connection is gone too, and the query reports it.
    let _ = tokio::time::timeout(crate::runtime::CONNECT_TIMEOUT, request).await;
}
