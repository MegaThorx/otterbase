//! How to reach a server, and how a saved connection looks. Neither ever
//! holds a password, so both can be stored and logged.

use std::{collections::BTreeMap, fmt};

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
    /// Settings only one driver understands.
    pub options: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPort {
    pub host: String,
    pub port: u16,
}

impl ConnectionParams {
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
    pub ca_file: Option<String>,
    pub certificate_file: Option<String>,
    pub key_file: Option<String>,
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
    pub params: ConnectionParams,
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
    pub key_passphrase: Option<Password>,
    pub ssh_passphrase: Option<Password>,
}

impl Credentials {
    pub fn password(password: Option<Password>) -> Self {
        Self {
            password,
            ..Self::default()
        }
    }
}
