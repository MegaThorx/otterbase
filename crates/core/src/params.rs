//! How to reach a server, and how a saved connection looks. Neither ever
//! holds a password, so both can be stored and logged.

use std::{
    collections::BTreeMap,
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::Path,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::driver;

/// Fields missing from an older or newer file take their defaults, so adding
/// one needs no migration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionParams {
    /// [`Driver::id`](crate::Driver::id) of the driver.
    pub driver: String,
    /// Where the database is, if it is a file: its whole path, or
    /// [`ConnectionParams::IN_MEMORY`]. Then the fields about a server mean
    /// nothing.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file: String,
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

/// Names in [`ConnectionParams::options`] for databases that are files.
pub mod file_options {
    /// How many seconds to wait for a lock.
    pub const BUSY_TIMEOUT: &str = "busy_timeout";
    pub const DEFAULT_BUSY_TIMEOUT: u32 = 5;
    /// `off` if foreign keys aren't checked.
    pub const FOREIGN_KEYS: &str = "foreign_keys";
    /// `true` if nobody changes the file, so that no locks are needed. For
    /// files on a disk that can't be written.
    pub const IMMUTABLE: &str = "immutable";
    /// What stands before the name of an attached database. The value is its
    /// path.
    pub const ATTACH: &str = "attach:";
}

fn seconds(seconds: u32) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds.into()))
}

/// Only ever compared.
fn target(parts: &impl Serialize) -> String {
    serde_json::to_string(parts).expect("strings and numbers")
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPort {
    pub host: String,
    pub port: u16,
}

impl ConnectionParams {
    /// In place of the path of a file, for a database that is gone when its
    /// connection closes.
    pub const IN_MEMORY: &str = ":memory:";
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

    /// Whether [`ConnectionParams::file`] says where the database is.
    pub fn is_file(&self) -> bool {
        !self.file.is_empty()
    }

    /// `user@host/database`, or the name of the file. With the port if it isn't
    /// the usual one: servers in containers often differ in nothing else.
    pub fn label(&self) -> String {
        if self.file == Self::IN_MEMORY {
            return "In memory".into();
        }
        if self.is_file() {
            let path = std::path::Path::new(&self.file);
            let name = path.file_name().map(|name| name.to_string_lossy());
            return name.map_or_else(|| self.file.clone(), |name| name.into_owned());
        }
        let usual = driver::by_id(&self.driver).and_then(|driver| driver.default_port());
        let host = match self.port {
            0 => self.host.clone(),
            port if usual == Some(port) || self.host.starts_with('/') => self.host.clone(),
            port => format!("{}:{port}", self.host),
        };
        let database = match self.database.is_empty() {
            // Only Postgres has a default, which is named like the user.
            true if self.driver == "mysql" => return format!("{}@{host}", self.user),
            true => &self.user,
            false => &self.database,
        };
        format!("{}@{host}/{database}", self.user)
    }

    /// The server and user that the password is for, and the way there: behind
    /// another SSH server, `localhost` is another machine.
    pub fn password_target(&self) -> String {
        let hosts: Vec<_> = self.hosts().collect();
        target(&(&self.driver, hosts, &self.user, self.ssh_target()))
    }

    /// The SSH servers and users that the answers in [`Credentials::ssh`] are
    /// for. The questions of `ssh` don't name everything, such as the port.
    pub fn ssh_target(&self) -> String {
        let target = |ssh: &SshSettings| {
            let SshSettings {
                host,
                port,
                user,
                key_file: _,
                jump_hosts,
                config_file,
            } = ssh;
            target(&(host, port, user, jump_hosts, config_file))
        };
        self.ssh.as_ref().map_or_else(String::new, target)
    }

    pub fn hosts(&self) -> impl Iterator<Item = (&str, u16)> {
        std::iter::once((self.host.as_str(), self.port)).chain(
            self.fallback_hosts
                .iter()
                .map(|other| (other.host.as_str(), other.port)),
        )
    }
}

/// Whether a host is surely neither this machine nor in a private network, so
/// that the way to it leads through networks of others. Several hosts are
/// separated by commas, and one of them is enough. Whatever is unclear counts
/// as near: this is for a hint, which must not cry wolf.
pub fn is_remote_host(host: &str) -> bool {
    host.split(',').any(|host| is_far(host.trim()))
}

fn is_far(host: &str) -> bool {
    // Nothing means the socket or `localhost`, and a path is a socket.
    if host.is_empty() || host.starts_with(['/', '@']) || Path::new(host).is_absolute() {
        return false;
    }
    let inner = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'));
    let host = inner.unwrap_or(host);
    // Only addresses of the link have a zone behind them.
    let (address, zone) = match host.split_once('%') {
        Some((address, zone)) => (address, Some(zone)),
        None => (host, None),
    };
    if let Ok(address) = address.parse::<IpAddr>() {
        return zone.is_none() && is_far_address(address);
    }
    if inner.is_some() || zone.is_some() {
        return false;
    }
    let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let mut labels = name.split('.');
    let last = labels.next_back().unwrap_or_default();
    let letter = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let is_name = name
        .split('.')
        .all(|label| !label.is_empty() && label.chars().all(letter));
    // Short ways to write an address, such as 127.1, end in a number.
    let ends_in_number = last.chars().all(|c| c.is_ascii_digit()) || last.starts_with("0x");
    // A name without a dot is looked up in the network around this machine.
    let is_single = labels.next().is_none();
    let is_near =
        matches!(last, "localhost" | "local" | "internal" | "lan") || name.ends_with(".home.arpa");
    is_name && !ends_in_number && !is_single && !is_near
}

fn is_far_address(address: IpAddr) -> bool {
    let v4 = |address: Ipv4Addr| {
        let [first, second, ..] = address.octets();
        let is_shared = first == 100 && (64..128).contains(&second);
        let is_near = address.is_unspecified()
            || address.is_loopback()
            || address.is_private()
            || address.is_link_local()
            || is_shared;
        !is_near
    };
    let v6 = |address: Ipv6Addr| {
        let first = address.segments()[0];
        let is_unique_local = first & 0xfe00 == 0xfc00;
        let is_link_local = first & 0xffc0 == 0xfe80;
        !(address.is_unspecified() || address.is_loopback() || is_unique_local || is_link_local)
    };
    match address {
        IpAddr::V4(address) => v4(address),
        IpAddr::V6(address) => match address.to_ipv4_mapped() {
            Some(address) => v4(address),
            None => v6(address),
        },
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

    /// What of this may be used with `to`, if it was given for `from`. No
    /// secret is ever offered to another server than the one it is for.
    pub fn moved(mut self, from: &ConnectionParams, to: &ConnectionParams) -> Self {
        if from.password_target() != to.password_target() {
            self.password = None;
        }
        if from.ssh_target() != to.ssh_target() {
            self.ssh.clear();
        }
        if from.tls.key_file != to.tls.key_file {
            self.key_passphrase = None;
        }
        self
    }
}

/// Which secrets are kept, but for another server than the one that the
/// connection leads to now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outdated {
    pub password: bool,
    pub ssh: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hosts_that_are_surely_far_are_remote() {
        let near = [
            // Nothing, sockets, and this machine.
            "",
            "  ",
            "/var/run/postgresql",
            "/tmp/mysql.sock",
            "@abstract",
            "localhost",
            "LOCALHOST",
            "localhost.",
            "db.localhost",
            "a.b.localhost.",
            "127.0.0.1",
            "127.255.255.254",
            " 127.0.0.1 ",
            "::1",
            "[::1]",
            "0.0.0.0",
            "::",
            // Private networks and those of one link.
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "fc00::1",
            "fd12:3456:789a::1",
            "[fd00::1]",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fe80::1",
            "[fe80::1]",
            "fe80::1%eth0",
            "[fe80::1%eth0]",
            "febf::1",
            "2001:db8::1%eth0",
            // Addresses of version 4 written as version 6.
            "::ffff:127.0.0.1",
            "::ffff:10.1.2.3",
            "[::ffff:192.168.1.1]",
            "::ffff:c0a8:101",
            // Names that the network around this machine answers.
            "db",
            "db.",
            "postgres-1",
            "db.local",
            "printer.LOCAL.",
            "db.internal",
            "db.eu-west-1.compute.internal",
            "nas.lan",
            "nas.home.arpa",
            // Unclear, so no hint.
            "127.1",
            "10.1",
            "2130706433",
            "0x7f.0.0.1",
            "1.2.3.4.5",
            "db.example.com:5432",
            "db..example.com",
            ".example.com",
            "db example.com",
            "[db.example.com]",
            "[not an address]",
            "user@db.example.com",
            "C:/data",
        ];
        for host in near {
            assert!(!is_remote_host(host), "{host:?}");
        }
        let far = [
            "db.example.com",
            "DB.Example.COM.",
            " db.example.com ",
            "my_db.example.com",
            "xn--bcher-kva.example",
            "localhost.example.com",
            "local.example.com",
            "internal.example.com",
            "lan.example.com",
            "notlocalhost.com",
            "db.locals",
            "db.arpa",
            "8.8.8.8",
            "1.1.1.1",
            "9.255.255.255",
            "11.0.0.0",
            "126.255.255.255",
            "128.0.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "192.167.255.255",
            "192.169.0.1",
            "169.253.255.255",
            "169.255.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "2001:db8::1",
            "[2001:db8::1]",
            "2a00:1450:4001:81b::200e",
            "fbff::1",
            "fe00::1",
            "fec0::1",
            "::2",
            "::ffff:8.8.8.8",
            "[::ffff:808:808]",
        ];
        for host in far {
            assert!(is_remote_host(host), "{host:?}");
        }
        // One host that is far is enough.
        assert!(is_remote_host("localhost,db.example.com"));
        assert!(is_remote_host("db.example.com, 10.0.0.1"));
        assert!(!is_remote_host("localhost,10.0.0.1,db.internal"));
        assert!(!is_remote_host(","));
    }

    #[test]
    fn secrets_stay_with_the_server_they_are_for() {
        let from = ConnectionParams {
            host: "a".into(),
            port: 5432,
            user: "me".into(),
            ssh: Some(SshSettings {
                host: "front".into(),
                ..SshSettings::default()
            }),
            ..ConnectionParams::default()
        };
        let known = Credentials {
            password: Some(Password::new("x")),
            key_passphrase: Some(Password::new("y")),
            ssh: BTreeMap::from([("me@front's password:".into(), Password::new("z"))]),
        };
        let check = |change: &dyn Fn(&mut ConnectionParams), password: bool, ssh: bool| {
            let mut to = from.clone();
            change(&mut to);
            let left = known.clone().moved(&from, &to);
            assert_eq!(left.password.is_none(), password, "{to:?}");
            assert_eq!(left.ssh.is_empty(), ssh, "{to:?}");
            assert!(left.key_passphrase.is_some());
        };
        check(&|_| {}, false, false);
        check(&|to| to.database = "other".into(), false, false);
        check(&|to| to.host = "b".into(), true, false);
        check(&|to| to.port = 1, true, false);
        check(&|to| to.user = "you".into(), true, false);
        check(
            &|to| to.fallback_hosts = vec![HostPort::default()],
            true,
            false,
        );
        check(&|to| to.ssh = None, true, true);
        let ssh = |change: fn(&mut SshSettings)| {
            move |to: &mut ConnectionParams| change(to.ssh.as_mut().unwrap())
        };
        check(&ssh(|ssh| ssh.host = "b".into()), true, true);
        check(&ssh(|ssh| ssh.port = Some(1)), true, true);
        check(&ssh(|ssh| ssh.user = Some("you".into())), true, true);
        check(&ssh(|ssh| ssh.jump_hosts = vec!["b".into()]), true, true);
        check(&ssh(|ssh| ssh.key_file = Some("k".into())), false, false);
    }
}
