//! How to reach a server, and how a saved connection looks. Neither ever
//! holds a password, so both can be stored and logged.

use std::{collections::BTreeMap, fmt, time::Duration};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Fields missing from an older or newer file take their defaults, so adding
/// one needs no migration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionParams {
    /// [`Driver::id`](crate::Driver::id) of the driver.
    pub driver: String,
    /// A host name, an address, or the folder of a Unix socket.
    pub host: String,
    pub port: u16,
    /// Tried in order when the first host doesn't answer.
    pub fallback_hosts: Vec<HostPort>,
    /// Empty means the name of the system user.
    pub user: String,
    /// Empty means the server's default.
    pub database: String,
    pub tls: TlsSettings,
    pub ssh: Option<SshSettings>,
    pub read_only: bool,
    /// Seconds to wait for each host. The default is
    /// [`ConnectionParams::DEFAULT_CONNECT_TIMEOUT`], and 0 waits forever.
    pub connect_timeout: Option<u32>,
    /// Seconds of silence after which the network is checked, so that a dead
    /// connection is noticed and firewalls don't drop a quiet one. The default
    /// is [`ConnectionParams::DEFAULT_KEEPALIVE`], and 0 turns it off.
    pub keepalive: Option<u32>,
    /// Settings only one driver understands.
    pub options: BTreeMap<String, String>,
}

fn seconds(seconds: u32) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds.into()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPort {
    pub host: String,
    pub port: u16,
}

impl ConnectionParams {
    pub const DEFAULT_CONNECT_TIMEOUT: u32 = 10;
    pub const DEFAULT_KEEPALIVE: u32 = 60;

    pub fn connect_timeout(&self) -> Option<Duration> {
        seconds(
            self.connect_timeout
                .unwrap_or(Self::DEFAULT_CONNECT_TIMEOUT),
        )
    }

    pub fn keepalive(&self) -> Option<Duration> {
        seconds(self.keepalive.unwrap_or(Self::DEFAULT_KEEPALIVE))
    }

    /// `user@host/database`.
    pub fn label(&self) -> String {
        let database = match self.database.is_empty() {
            true => &self.user,
            false => &self.database,
        };
        format!("{}@{}/{database}", self.user, self.host)
    }

    pub fn hosts(&self) -> impl Iterator<Item = (&str, u16)> {
        std::iter::once((self.host.as_str(), self.port)).chain(
            self.fallback_hosts
                .iter()
                .map(|other| (other.host.as_str(), other.port)),
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TlsSettings {
    pub mode: TlsMode,
    /// Authorities to trust. [`TlsSettings::SYSTEM`] means those the system
    /// trusts. The default is `~/.postgresql/root.crt`, if it exists.
    pub ca_file: Option<String>,
    /// Certificates that were taken back.
    pub crl_file: Option<String>,
    /// Shows the server who we are.
    pub certificate_file: Option<String>,
    pub key_file: Option<String>,
}

impl TlsSettings {
    /// Written in place of a file name, as in `libpq`.
    pub const SYSTEM: &str = "system";
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TlsMode {
    Disable,
    /// Encrypted if the server can, plain otherwise.
    #[default]
    Prefer,
    /// Encrypted, without checking who answers.
    Require,
    /// Encrypted, and the certificate must come from a trusted authority.
    VerifyCa,
    /// As above, and the certificate must also match the host name.
    VerifyFull,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshSettings {
    /// A host name, or an alias from `~/.ssh/config`.
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub key_file: Option<String>,
    /// Passed on in order, as in `ssh -J`.
    pub jump_hosts: Vec<String>,
    /// Read instead of `~/.ssh/config`.
    pub config_file: Option<String>,
}

/// A connection as the user saved it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: Uuid,
    pub name: String,
    pub folder: Option<Uuid>,
    #[serde(default)]
    pub color: Option<ConnectionColor>,
    #[serde(default)]
    pub environment: Environment,
    #[serde(default)]
    pub remember: Remember,
    pub params: ConnectionParams,
}

/// How long the passwords of a connection are kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Remember {
    /// In the system's keychain.
    Keychain,
    /// Until the app quits.
    #[default]
    Session,
    /// Asked for each time the connection is opened.
    Never,
}

impl ConnectionProfile {
    /// A new profile named after its server.
    pub fn new(params: ConnectionParams) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: params.label(),
            folder: None,
            color: None,
            environment: Environment::default(),
            remember: Remember::default(),
            params,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectionColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Environment {
    #[default]
    Unspecified,
    Development,
    Test,
    Staging,
    Production,
}

/// A password or passphrase. It can't be printed or serialized by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(…)")
    }
}

/// The secrets one connection needs, kept in memory while it is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credentials {
    pub password: Option<Password>,
    /// Opens the key of the client certificate.
    pub key_passphrase: Option<Password>,
    /// What `ssh` may be told, by the exact text of its question. The question
    /// names the host or the key file, so the password of one host is never
    /// sent to another.
    pub ssh: BTreeMap<String, Password>,
}

impl Credentials {
    pub fn password(password: Option<Password>) -> Self {
        Self {
            password,
            ..Self::default()
        }
    }
}
