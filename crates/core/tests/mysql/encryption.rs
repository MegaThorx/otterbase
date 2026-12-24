//! Encryption and tunnels, against the servers of `scripts/test-conn up mysql`.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    common::{events, fetch, open_with},
    server::series,
};
use otterbase_core::{
    ConnectError, ConnectErrorKind, Connection, ConnectionProfile, Core, Credentials, Identity,
    Password, QueryEvent, Question, parse_url,
};
#[cfg(unix)]
use otterbase_core::{SshSettings, transport::askpass};

const MYSQL: u16 = 55341;
const MARIADB: u16 = 55342;
#[cfg(unix)]
const SSH: u16 = 55322;

struct Servers {
    core: Core,
    folder: PathBuf,
}

fn servers() -> Option<Servers> {
    let Some(folder) = std::env::var_os("OTTERBASE_TEST_CONN_MYSQL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_CONN_MYSQL is not set");
        return None;
    };
    Some(Servers {
        core: Core::new().unwrap(),
        folder: folder.into(),
    })
}

impl Servers {
    /// `login` is a user, or one with a password. `$` stands for the folder
    /// with the certificates.
    fn profile(&self, login: &str, host: &str, rest: &str) -> (ConnectionProfile, Credentials) {
        let rest = rest.replace('$', self.folder.to_str().unwrap());
        let url = format!("mysql://{login}@{host}/?{rest}");
        let (params, credentials) = parse_url(&url).unwrap();
        (ConnectionProfile::new(params), credentials)
    }

    fn open(&self, login: &str, host: &str, rest: &str) -> Result<Connection, ConnectError> {
        let (profile, credentials) = self.profile(login, host, rest);
        self.core
            .open(&profile, credentials)
            .recv_blocking()
            .unwrap()
    }

    #[track_caller]
    fn fails(&self, login: &str, host: &str, rest: &str, kind: ConnectErrorKind, says: &str) {
        let Err(error) = self.open(login, host, rest) else {
            panic!("{rest} worked");
        };
        assert_eq!(error.kind, kind, "{rest}: {error}");
        assert!(error.message.contains(says), "{rest}: {error}");
    }

    /// An answer to every question about the tunnel's host key.
    #[cfg(unix)]
    fn tunnel(&self, host: &str, login: &str) -> Result<Connection, ConnectError> {
        askpass::set_helper(PathBuf::from(env!("CARGO_BIN_EXE_otterbase-askpass")));
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        let text = format!(
            "Host front\n HostName 127.0.0.1\n Port {SSH}\n User otter\n UserKnownHostsFile {}\n \
             GlobalKnownHostsFile /dev/null\n IdentitiesOnly yes\n IdentityAgent none\n \
             IdentityFile {}\n",
            home.path().join("known_hosts").display(),
            self.folder.join("id").display(),
        );
        std::fs::write(&config, text).unwrap();
        let (mut profile, credentials) = self.profile(login, "localhost", "ssl-mode=disabled");
        profile.params.host = host.into();
        profile.params.ssh = Some(SshSettings {
            host: "front".into(),
            config_file: Some(config.display().to_string()),
            ..SshSettings::default()
        });
        open_with(&self.core, &profile, credentials, |prompt| prompt.accept())
    }
}

/// What the client and the server think about the encryption.
#[track_caller]
fn identity(connection: &Connection) -> Option<Identity> {
    let ours = connection.server().encryption.as_ref();
    let rows = fetch(
        connection.metadata(),
        "show session status like 'Ssl_version'",
    )
    .unwrap();
    let theirs = rows.iter().next().unwrap().text(1).to_owned();
    let version = ours.map_or_else(String::new, |ours| ours.version.replace(' ', "v"));
    assert_eq!(theirs, version);
    ours.map(|encryption| encryption.identity)
}

/// Stops a query, which takes a second connection, and one that isn't wanted
/// any more, which takes another.
#[track_caller]
fn assert_stopping_works(connection: &Connection) {
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    // Ten gigabytes.
    let numbers = series(1_000_000);
    let endless = &format!("select a, repeat('x', 10000) from ({numbers}) n");
    for cancels in [true, false] {
        let query = session.execute(endless, 10);
        let rx = query.events();
        while !matches!(rx.recv_blocking().unwrap(), QueryEvent::Paused) {}
        let started = Instant::now();
        match cancels {
            true => query.cancel(),
            false => query.finish(),
        }
        let last = events(&query).pop();
        assert_eq!(
            cancels,
            matches!(last, Some(QueryEvent::Failed(_))),
            "{last:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(fetch(&session, "select 1").unwrap().len(), 1);
    }
}

#[test]
fn every_mode_does_what_it_says() {
    use ConnectErrorKind::Untrusted;
    let Some(servers) = servers() else { return };
    for port in [MYSQL, MARIADB] {
        let host = &format!("localhost:{port}");
        let ok = |rest: &str| identity(&servers.open("root", host, rest).unwrap());
        assert_eq!(ok(""), Some(Identity::Unchecked), "encrypted by default");
        assert_eq!(ok("ssl-mode=disabled"), None);
        assert_eq!(ok("ssl-mode=required"), Some(Identity::Unchecked));
        let ca = "ssl-ca=$/ca.crt";
        assert_eq!(
            ok(&format!("ssl-mode=verify-ca&{ca}")),
            Some(Identity::Authority)
        );
        let full = &format!("ssl-mode=verify-identity&{ca}");
        assert_eq!(ok(full), Some(Identity::Host));
        let by_address = &format!("127.0.0.1:{port}");
        servers.fails(
            "root",
            by_address,
            full,
            Untrusted,
            "is for localhost, not for",
        );
        let other = "ssl-mode=verify-ca&ssl-ca=$/other-ca.crt";
        servers.fails(
            "root",
            host,
            other,
            Untrusted,
            "isn't from an authority you trust",
        );
        let revoked = &format!("ssl-mode=verify-ca&{ca}&ssl-crl=$/revoked.crl");
        servers.fails("root", host, revoked, Untrusted, "taken back");
        // Like Postgres, this mode puts up with anything.
        assert_eq!(ok("ssl-mode=preferred&ssl-ca=$/other-ca.crt"), None);
    }
}

#[test]
fn stopping_is_encrypted_like_the_session() {
    use ConnectErrorKind::Authentication;
    let Some(servers) = servers() else { return };
    for port in [MYSQL, MARIADB] {
        // The server lets this user in only with encryption, for whatever
        // reason they come.
        let (login, host) = ("encrypted_only:otter", &format!("localhost:{port}"));
        servers.fails(login, host, "ssl-mode=disabled", Authentication, "");
        let connection = servers.open(login, host, "").unwrap();
        assert_stopping_works(&connection);
    }
}

#[test]
fn client_certificates() {
    use ConnectErrorKind::Authentication;
    let Some(servers) = servers() else { return };
    for port in [MYSQL, MARIADB] {
        let host = &format!("localhost:{port}");
        servers.fails("cert_user", host, "ssl-mode=required", Authentication, "");
        let shown = "ssl-mode=required&ssl-cert=$/client.crt&ssl-key=$/client.key";
        let connection = servers.open("cert_user", host, shown).unwrap();
        assert_stopping_works(&connection);

        let encrypted = "ssl-mode=required&ssl-cert=$/client.crt&ssl-key=$/client-encrypted.key";
        let (profile, _) = servers.profile("cert_user", host, encrypted);
        let connection = open_with(&servers.core, &profile, Credentials::default(), |prompt| {
            assert!(matches!(prompt.question, Question::KeyPassphrase { .. }));
            prompt.answer(Password::new("otter"));
        });
        assert_stopping_works(&connection.unwrap());
    }
}

/// Every way to log in, with a server that hasn't seen the password yet and one
/// that has.
#[test]
fn passwords_get_through_every_way() {
    let Some(servers) = servers() else { return };
    let logins = [
        (MYSQL, "password_user:otter"),
        (MYSQL, "sha256_user:otter"),
        (MARIADB, "password_user:otter"),
    ];
    for (port, login) in logins {
        let host = &format!("127.0.0.1:{port}");
        for mode in ["disabled", "required"] {
            let root = servers.open("root", host, "").unwrap();
            fetch(root.metadata(), "flush privileges").unwrap();
            for _ in 0..2 {
                let rest = format!("ssl-mode={mode}");
                servers.open(login, host, &rest).unwrap();
            }
        }
    }
}

#[test]
fn asks_for_the_password_until_it_is_right() {
    let Some(servers) = servers() else { return };
    let (profile, _) = servers.profile("password_user", &format!("localhost:{MYSQL}"), "");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let heard = asked.clone();
    let connection = open_with(
        &servers.core,
        &profile,
        Credentials::default(),
        move |prompt| {
            let Question::Password { user, refused } = &prompt.question else {
                panic!("{:?}", prompt.question);
            };
            assert_eq!(user, "password_user");
            let mut asked = heard.lock().unwrap();
            asked.push(refused.is_some());
            let answer = ["wrong", "otter"][asked.len() - 1];
            prompt.answer(Password::new(answer));
        },
    );
    let connection = connection.unwrap();
    assert_eq!(*asked.lock().unwrap(), [false, true]);
    // The answer counts for all that comes after.
    assert_eq!(connection.credentials().password.unwrap().reveal(), "otter");
    assert_stopping_works(&connection);
}

#[test]
#[cfg(unix)]
fn tunnels_carry_everything() {
    let Some(servers) = servers() else { return };
    let root = servers
        .open("root", &format!("localhost:{MYSQL}"), "")
        .unwrap();
    for login in ["password_user:otter", "sha256_user:otter"] {
        for host in ["localhost", "/var/lib/mysql/server.sock"] {
            // So that the server wants the password itself.
            fetch(root.metadata(), "flush privileges").unwrap();
            let connection = servers.tunnel(host, login).unwrap();
            assert_eq!(identity(&connection), None);
            assert_stopping_works(&connection);
            drop(connection);
        }
    }
}

/// The programs take the same way as we do, and never see the password.
#[test]
#[cfg(unix)]
fn backups_go_the_same_way() {
    let Some(servers) = servers() else { return };
    let programs = crate::backup::programs();
    let grant = "create database if not exists otter_way; \
                 create table if not exists otter_way.t (a int); \
                 replace into otter_way.t values (1); \
                 grant all on otter_way.* to encrypted_only, password_user";
    for (port, login) in [
        (MYSQL, "encrypted_only:otter"),
        (MARIADB, "encrypted_only:otter"),
        (SSH, "password_user:otter"),
    ] {
        let direct = if port == SSH { MYSQL } else { port };
        let root = servers.open("root", &format!("localhost:{direct}"), "");
        let root = root.unwrap();
        fetch(root.metadata(), grant).unwrap();
        fetch(root.metadata(), "flush privileges").unwrap();
        for programs in &programs {
            let connection = match port {
                SSH => servers.tunnel("localhost", login).unwrap(),
                _ => {
                    let host = format!("localhost:{port}");
                    servers.open(login, &host, "ssl-mode=required").unwrap()
                }
            };
            let folder = tempfile::tempdir().unwrap();
            crate::backup::there_and_back(&connection, "otter_way", folder.path(), programs);
        }
        fetch(root.metadata(), "drop database otter_way").unwrap();
    }
}

/// So does the program in the terminal.
#[test]
#[cfg(unix)]
fn terminals_go_the_same_way() {
    let Some(servers) = servers() else { return };
    let programs = crate::backup::programs();
    for (port, login) in [
        (MYSQL, "encrypted_only:otter"),
        (MARIADB, "encrypted_only:otter"),
        (SSH, "password_user:otter"),
    ] {
        for programs in &programs {
            let connection = match port {
                SSH => servers.tunnel("localhost", login).unwrap(),
                _ => {
                    let host = format!("localhost:{port}");
                    servers.open(login, &host, "ssl-mode=required").unwrap()
                }
            };
            let client = crate::client::prepare(&connection, programs, false);
            let user = login.split(':').next().unwrap();
            let who = crate::client::ask(&client, "select substring_index(user(), '@', 1)");
            assert_eq!(who, user);
            let version = "show session status like 'Ssl_version'";
            let version = crate::client::ask(&client, version);
            assert_eq!(version.contains("TLS"), port != SSH, "{version}");
            // Neither the arguments nor the environment give the password away.
            let shown = format!("{:?}{:?}", client.arguments, client.environment);
            assert!(
                !shown.contains(":otter") && !shown.contains("=otter\""),
                "{shown}"
            );
            let socket = client.arguments.iter().find_map(|argument| {
                Some(PathBuf::from(argument.to_str()?.strip_prefix("--socket=")?))
            });
            let socket = socket.unwrap();
            assert!(socket.exists());
            // The way closes with it.
            drop(client);
            assert!(!socket.exists());
        }
    }
}
