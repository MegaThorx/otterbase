//! Encryption against the servers of `scripts/test-conn up`.

mod common;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use common::{assert_cancel_works, fetch, open_with, test_conn};
use otterbase_core::{
    ConnectError, ConnectErrorKind, Connection, ConnectionProfile, Core, Credentials, Identity,
    Password, Question, parse_url,
};

struct Servers {
    core: Core,
    folder: PathBuf,
}

const TLS: u16 = 55441;
const OLD: u16 = 55442;
/// Set for a test that runs itself again with another home folder.
const CHILD: &str = "OTTERBASE_TEST_CHILD";

fn servers() -> Option<Servers> {
    let own = std::env::home_dir().unwrap().join(".postgresql");
    if own.exists() && std::env::var_os(CHILD).is_none() {
        eprintln!(
            "SKIPPED: the files in {} would change the results",
            own.display()
        );
        return None;
    }
    Some(Servers {
        core: Core::new().unwrap(),
        folder: test_conn()?,
    })
}

impl Servers {
    fn profile(&self, user: &str, host: &str, port: u16, rest: &str) -> ConnectionProfile {
        let rest = rest.replace('$', self.folder.to_str().unwrap());
        let url = format!("postgres://{user}@{host}:{port}/postgres?{rest}");
        ConnectionProfile::new(parse_url(&url).unwrap().0)
    }

    fn open(
        &self,
        user: &str,
        host: &str,
        port: u16,
        rest: &str,
    ) -> Result<Connection, ConnectError> {
        let profile = self.profile(user, host, port, rest);
        let opened = self.core.open(&profile, Credentials::default());
        opened.recv_blocking().unwrap()
    }

    #[track_caller]
    fn fails(&self, host: &str, port: u16, rest: &str, kind: ConnectErrorKind, says: &str) {
        let Err(error) = self.open("postgres", host, port, rest) else {
            panic!("{rest} worked");
        };
        assert_eq!(error.kind, kind, "{error}");
        assert!(error.message.contains(says), "{error}");
    }
}

/// What the client and the server think about the encryption.
#[track_caller]
fn identity(connection: &Connection) -> Option<Identity> {
    let ours = connection.server().encryption.as_ref();
    let sql = "select ssl::text, version from pg_stat_ssl where pid = pg_backend_pid()";
    let rows = fetch(connection.metadata(), sql).unwrap();
    let theirs = rows.iter().next().unwrap();
    assert_eq!(theirs.get(0) == Some("true"), ours.is_some());
    if let Some(ours) = ours {
        assert_eq!(ours.version.replace(' ', "v"), theirs.get(1).unwrap());
    }
    ours.map(|encryption| encryption.identity)
}

#[test]
fn every_mode_does_what_it_says() {
    let Some(servers) = servers() else { return };
    let open = |rest: &str| servers.open("postgres", "localhost", TLS, rest);
    let ok = |rest: &str| identity(&open(rest).unwrap());
    assert_eq!(ok("sslmode=disable"), None);
    assert_eq!(ok("sslmode=prefer"), Some(Identity::Unchecked));
    assert_eq!(ok("sslmode=require"), Some(Identity::Unchecked));
    let ca = "sslrootcert=$/ca.crt";
    assert_eq!(
        ok(&format!("sslmode=verify-ca&{ca}")),
        Some(Identity::Authority)
    );
    assert_eq!(
        ok(&format!("sslmode=verify-full&{ca}")),
        Some(Identity::Host)
    );
    // Like `libpq`, “require” checks the authority if it is given one.
    assert_eq!(
        ok(&format!("sslmode=require&{ca}")),
        Some(Identity::Authority)
    );
    assert_eq!(
        ok(&format!("sslmode=require&sslnegotiation=direct&{ca}")),
        Some(Identity::Authority)
    );
}

#[test]
fn a_wrong_certificate_is_refused() {
    use ConnectErrorKind::{Invalid, Untrusted};
    let Some(servers) = servers() else { return };
    let fails = |host, rest: &str, kind, says| servers.fails(host, TLS, rest, kind, says);
    let other = "sslrootcert=$/other-ca.crt";
    for mode in ["require", "verify-ca", "verify-full"] {
        let rest = format!("sslmode={mode}&{other}");
        fails(
            "localhost",
            &rest,
            Untrusted,
            "isn't from an authority you trust",
        );
    }
    // The certificate is for `localhost` only.
    let ca = "sslrootcert=$/ca.crt";
    let rest = format!("sslmode=verify-full&{ca}");
    fails(
        "127.0.0.1",
        &rest,
        Untrusted,
        "is for localhost, not for 127.0.0.1",
    );
    let by_address = servers.open(
        "postgres",
        "127.0.0.1",
        TLS,
        &format!("sslmode=verify-ca&{ca}"),
    );
    assert_eq!(identity(&by_address.unwrap()), Some(Identity::Authority));
    // The system doesn't know our authority.
    let system = "sslmode=verify-full&sslrootcert=system";
    fails(
        "localhost",
        system,
        Untrusted,
        "isn't from an authority you trust",
    );
    let weak = "sslmode=verify-ca&sslrootcert=system";
    fails("localhost", weak, Invalid, "host name");
    let missing = "sslmode=verify-ca&sslrootcert=$/nothing.crt";
    fails("localhost", missing, Invalid, "doesn't exist");
    let empty = "sslmode=verify-ca&sslrootcert=$/index.txt.attr";
    assert!(servers.open("postgres", "localhost", TLS, empty).is_err());
    let revoked = format!("sslmode=verify-ca&{ca}&sslcrl=$/revoked.crl");
    fails("localhost", &revoked, Untrusted, "taken back");
    let fine = format!("sslmode=verify-ca&{ca}&sslcrl=$/empty.crl");
    servers.open("postgres", "localhost", TLS, &fine).unwrap();
}

/// Version 1, no alternative names, signed by itself: what many tutorials
/// used to produce.
#[test]
fn an_old_self_signed_certificate_can_be_trusted_by_itself() {
    let Some(servers) = servers() else { return };
    let ok = |host, rest| identity(&servers.open("postgres", host, OLD, rest).unwrap());
    assert_eq!(
        ok("localhost", "sslmode=require"),
        Some(Identity::Unchecked)
    );
    assert_eq!(
        ok("localhost", "sslmode=verify-full&sslrootcert=$/old.crt"),
        Some(Identity::Host)
    );
    let untrusted = ConnectErrorKind::Untrusted;
    let own = "sslmode=verify-full&sslrootcert=$/old.crt";
    servers.fails("127.0.0.1", OLD, own, untrusted, "not for 127.0.0.1");
    let ca = "sslmode=verify-full&sslrootcert=$/ca.crt";
    servers.fails(
        "localhost",
        OLD,
        ca,
        untrusted,
        "trusted: it is in an outdated format",
    );
}

#[test]
fn prefer_goes_on_without_encryption_if_it_must() {
    let Some(servers) = servers() else { return };
    let connection = |user, rest| servers.open(user, "localhost", TLS, rest);
    // The server's rules only allow this user without.
    let plain = connection("plain_only", "sslmode=prefer").unwrap();
    assert_eq!(identity(&plain), None);
    let error = connection("plain_only", "sslmode=require").err().unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Refused, "{error}");
    let error = connection("encrypted_only", "sslmode=disable")
        .err()
        .unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Refused, "{error}");
    connection("encrypted_only", "sslmode=prefer").unwrap();
    // The handshake fails, which `prefer` accepts.
    let distrusted = connection("postgres", "sslmode=prefer&sslrootcert=$/other-ca.crt").unwrap();
    assert_eq!(identity(&distrusted), None);

    // A server that can't encrypt at all.
    let Some(url) = common::url() else { return };
    let (mut params, credentials) = parse_url(&url).unwrap();
    let mut open = |mode| {
        params.tls.mode = mode;
        let profile = ConnectionProfile::new(params.clone());
        let opened = servers.core.open(&profile, credentials.clone());
        opened.recv_blocking().unwrap()
    };
    use otterbase_core::TlsMode::{Prefer, Require};
    assert_eq!(identity(&open(Prefer).unwrap()), None);
    let error = open(Require).err().unwrap();
    assert!(error.message.contains("doesn't support encryption"));
}

#[test]
fn client_certificates() {
    let Some(servers) = servers() else { return };
    let open = |rest: &str| {
        let rest = format!("sslmode=verify-full&sslrootcert=$/ca.crt&{rest}");
        servers.open("cert_user", "localhost", TLS, &rest)
    };
    let connection = open("sslcert=$/client.crt&sslkey=$/client.key").unwrap();
    assert_eq!(
        fetch(connection.metadata(), "select current_user")
            .unwrap()
            .len(),
        1
    );
    let error = open("").err().unwrap();
    assert!(error.message.contains("certificate"), "{error}");
    let error = open("sslcert=$/client.crt").err().unwrap();
    assert!(error.message.contains("needs a key"), "{error}");
    // Someone else's key, and a certificate the server doesn't know.
    assert!(open("sslcert=$/client.crt&sslkey=$/server.key").is_err());
    let error = open("sslcert=$/old.crt&sslkey=$/old.key").err().unwrap();
    assert!(error.message.contains("client certificate"), "{error}");
    let error = open("sslcert=$/client.crt&sslkey=$/client-legacy.key")
        .err()
        .unwrap();
    assert!(error.message.contains("openssl pkcs8 -topk8"), "{error}");
}

#[test]
fn an_encrypted_key_asks_for_its_passphrase() {
    let Some(servers) = servers() else { return };
    let rest = "sslmode=require&sslcert=$/client.crt&sslkey=$/client-encrypted.key";
    let profile = servers.profile("cert_user", "localhost", TLS, rest);
    let error = servers.core.open(&profile, Credentials::default());
    let error = error.recv_blocking().unwrap().err().unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Authentication);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let questions = asked.clone();
    let connection = open_with(
        &servers.core,
        &profile,
        Credentials::default(),
        move |prompt| {
            let Question::KeyPassphrase { refused, .. } = prompt.question else {
                panic!("{prompt:?}");
            };
            questions.lock().unwrap().push(refused);
            prompt.answer(Password::new(if refused { "otter" } else { "wrong" }));
        },
    )
    .unwrap();
    assert_eq!(*asked.lock().unwrap(), [false, true]);
    // Further sessions know it already.
    connection.open_session().recv_blocking().unwrap().unwrap();
    assert_eq!(asked.lock().unwrap().len(), 2);
}

#[test]
#[cfg(unix)]
fn a_key_that_others_can_read_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(servers) = servers() else { return };
    let folder = tempfile::tempdir().unwrap();
    let key = folder.path().join("open.key");
    std::fs::copy(servers.folder.join("client.key"), &key).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
    let rest = format!("sslcert=$/client.crt&sslkey={}", key.display());
    let error = servers.open("cert_user", "localhost", TLS, &rest);
    assert!(error.err().unwrap().message.contains("chmod 600"));
}

#[test]
fn passwords_are_asked_for_and_bound_to_the_encryption() {
    let Some(servers) = servers() else { return };
    let rest = "sslmode=require&channel_binding=require";
    let profile = servers.profile("scram_user", "localhost", TLS, rest);
    let connection =
        open_with(
            &servers.core,
            &profile,
            Credentials::default(),
            |prompt| match &prompt.question {
                Question::Password { refused: None, .. } => prompt.answer(Password::new("wrong")),
                Question::Password { user, .. } => {
                    assert_eq!(user, "scram_user");
                    prompt.answer(Password::new("otter"));
                }
                other => panic!("{other:?}"),
            },
        )
        .unwrap();
    assert_eq!(identity(&connection), Some(Identity::Unchecked));
    let kept = connection.credentials().password.unwrap();
    assert_eq!(kept.reveal(), "otter");
    // Without encryption there is nothing to bind to.
    let rest = "sslmode=disable&channel_binding=require";
    let profile = servers.profile("scram_user", "localhost", TLS, rest);
    let credentials = Credentials::password(Some(Password::new("otter")));
    let opened = servers.core.open(&profile, credentials).recv_blocking();
    assert_eq!(
        opened.unwrap().err().unwrap().kind,
        ConnectErrorKind::Untrusted
    );
}

#[test]
fn cancelling_is_encrypted_too() {
    let Some(servers) = servers() else { return };
    for rest in [
        "sslmode=verify-full&sslrootcert=$/ca.crt",
        "sslmode=require&sslnegotiation=direct",
        "sslmode=disable",
    ] {
        let connection = servers.open("postgres", "localhost", TLS, rest).unwrap();
        assert_cancel_works(connection.metadata());
    }
}

#[test]
fn default_files_are_used() {
    let Some(servers) = servers() else { return };
    if std::env::var_os(CHILD).is_some() {
        let connection = servers.open("cert_user", "localhost", TLS, "").unwrap();
        assert_eq!(identity(&connection), Some(Identity::Authority));
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let (variable, name) = match cfg!(windows) {
        true => ("APPDATA", "postgresql"),
        false => ("HOME", ".postgresql"),
    };
    let folder = home.path().join(name);
    std::fs::create_dir(&folder).unwrap();
    for (from, to) in [
        ("ca.crt", "root.crt"),
        ("client.crt", "postgresql.crt"),
        ("client.key", "postgresql.key"),
    ] {
        std::fs::copy(servers.folder.join(from), folder.join(to)).unwrap();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "default_files_are_used", "--nocapture"])
        .env(variable, home.path())
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
