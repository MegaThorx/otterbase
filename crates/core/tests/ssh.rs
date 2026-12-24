//! Tunnels to the servers of `scripts/test-conn up`, with a configuration and
//! known hosts of their own. The user's `~/.ssh` is never read.
#![cfg(unix)]

mod common;

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use common::{assert_cancel_works, fetch, open_with, test_conn};
use otterbase_core::{
    ConnectError, ConnectErrorKind, Connection, ConnectionProfile, Core, Credentials, Outdated,
    Password, Prompts, Question, SshSettings, parse_url,
    transport::{askpass, ssh},
};
use tempfile::TempDir;

const FRONT: u16 = 55422;

struct Setup {
    core: Core,
    /// Holds the configuration and the known hosts. Its name is in the
    /// arguments of every `ssh` that uses them.
    folder: TempDir,
}

type Asked = Arc<Mutex<Vec<Question>>>;

impl Setup {
    /// `rest` is added to the configuration of every host.
    fn new(rest: &str) -> Option<Self> {
        let servers = test_conn()?;
        if one_for_each_stream() {
            ssh::start_one_for_each_stream();
        }
        askpass::set_helper(PathBuf::from(env!("CARGO_BIN_EXE_otterbase-askpass")));
        let folder = tempfile::tempdir().unwrap();
        let known = folder.path().join("known_hosts");
        let config = format!(
            "Host front\n HostName 127.0.0.1\n Port {FRONT}\n\
             Host back\n HostName 127.0.0.1\n Port 2222\n ProxyJump front\n\
             Host *\n User otter\n UserKnownHostsFile {}\n GlobalKnownHostsFile /dev/null\n\
             IdentitiesOnly yes\n IdentityAgent none\n UpdateHostKeys no\n {}\n",
            known.display(),
            rest.replace('$', servers.to_str().unwrap()),
        );
        fs::write(folder.path().join("config"), config).unwrap();
        Some(Self {
            core: Core::new().unwrap(),
            folder,
        })
    }

    fn with_key() -> Option<Self> {
        Self::new("IdentityFile $/id")
    }

    fn known_hosts(&self) -> PathBuf {
        self.folder.path().join("known_hosts")
    }

    fn profile(&self, host: &str, change: impl FnOnce(&mut SshSettings)) -> ConnectionProfile {
        let url = "postgres://postgres@localhost/postgres?sslmode=disable";
        let mut profile = ConnectionProfile::new(parse_url(url).unwrap().0);
        let mut ssh = SshSettings {
            host: host.into(),
            config_file: Some(self.folder.path().join("config").display().to_string()),
            ..SshSettings::default()
        };
        change(&mut ssh);
        profile.params.ssh = Some(ssh);
        profile
    }

    /// Opens a connection for a user who trusts every key, and answers each
    /// other question with the result of `answer`.
    fn open(
        &self,
        profile: &ConnectionProfile,
        credentials: Credentials,
        answer: impl Fn(&Question) -> Option<&'static str> + Send + 'static,
    ) -> (Result<Connection, ConnectError>, Asked) {
        let asked = Asked::default();
        let questions = asked.clone();
        let result = open_with(&self.core, profile, credentials, move |prompt| {
            questions.lock().unwrap().push(prompt.question.clone());
            match (&prompt.question, answer(&prompt.question)) {
                (Question::HostKey { .. }, _) => prompt.accept(),
                (_, Some(text)) => prompt.answer(Password::new(text)),
                (_, None) => drop(prompt),
            }
        });
        (result, asked)
    }

    /// The `ssh` processes of this test, by their number.
    fn processes(&self) -> Vec<u32> {
        let name = self.folder.path().to_str().unwrap();
        let entries = fs::read_dir("/proc").unwrap().flatten();
        entries
            .filter_map(|entry| {
                let id = entry.file_name().to_str()?.parse().ok()?;
                let line = fs::read_to_string(entry.path().join("cmdline")).ok()?;
                (line.starts_with("ssh") && line.contains(name)).then_some(id)
            })
            .collect()
    }

    #[track_caller]
    fn assert_all_gone(&self) {
        let started = Instant::now();
        while !self.processes().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(3), "ssh is left");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Whether to test the way it is done on Windows.
fn one_for_each_stream() -> bool {
    std::env::var_os("OTTERBASE_TEST_SSH_STREAMS").is_some()
}

fn nothing(_: &Question) -> Option<&'static str> {
    None
}

fn is_host_key(question: &Question) -> bool {
    matches!(question, Question::HostKey { .. })
}

#[test]
fn one_tunnel_carries_everything_and_ends_with_the_connection() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    let profile = setup.profile("front", |_| {});
    let (connection, asked) = setup.open(&profile, Credentials::default(), nothing);
    let connection = connection.unwrap();
    {
        let asked = asked.lock().unwrap();
        let [Question::HostKey { host, key }] = &asked[..] else {
            panic!("{asked:?}")
        };
        assert!(host.contains("[127.0.0.1]:55422"), "{host}");
        assert!(key.starts_with("ED25519 SHA256:"), "{key}");
    }
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    assert_cancel_works(&session);
    assert_cancel_works(connection.metadata());
    let sessions = if one_for_each_stream() { 2 } else { 1 };
    // Those of the cancel requests may still be about to end.
    let started = Instant::now();
    while setup.processes().len() != sessions {
        assert!(started.elapsed() < Duration::from_secs(5), "ssh is left");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The tunnel lives as long as any session does.
    drop(connection);
    assert_eq!(fetch(&session, "select 1").unwrap().len(), 1);
    drop(session);
    setup.assert_all_gone();
    // The key is known now.
    let (again, asked) = setup.open(&profile, Credentials::default(), nothing);
    again.unwrap();
    assert!(asked.lock().unwrap().is_empty());
}

#[test]
fn an_unknown_key_needs_a_yes() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    let profile = setup.profile("front", |_| {});
    let refused = open_with(&setup.core, &profile, Credentials::default(), drop);
    let error = refused.err().unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Untrusted, "{error}");
    // Without anyone to ask it is a no as well.
    let opened = setup.core.open(&profile, Credentials::default());
    let error = opened.recv_blocking().unwrap().err().unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Untrusted, "{error}");
    assert!(!setup.known_hosts().exists());
    setup.assert_all_gone();
}

#[test]
fn a_changed_key_is_never_accepted() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    let other = "[127.0.0.1]:55422 ssh-ed25519 \
                 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl\n";
    fs::write(setup.known_hosts(), other).unwrap();
    let profile = setup.profile("front", |_| {});
    let (result, asked) = setup.open(&profile, Credentials::default(), nothing);
    let error = result.err().unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Untrusted);
    assert!(error.message.contains("another key than before"), "{error}");
    assert!(
        error.message.contains("New key: ED25519 SHA256:"),
        "{error}"
    );
    assert!(error.message.contains("remove line 1 from"), "{error}");
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!(fs::read_to_string(setup.known_hosts()).unwrap(), other);
    setup.assert_all_gone();
}

#[test]
fn passwords_are_asked_for_again_when_they_are_wrong() {
    let Some(setup) = Setup::new("PubkeyAuthentication no") else {
        return;
    };
    let profile = setup.profile("front", |_| {});
    let answer = |question: &Question| match question {
        Question::Ssh { refused: false, .. } => Some("wrong"),
        _ => Some("otter"),
    };
    let (connection, asked) = setup.open(&profile, Credentials::default(), answer);
    let kept = connection.unwrap().credentials();
    assert_eq!(asked.lock().unwrap().len(), 3);
    let (text, password) = kept.ssh.first_key_value().unwrap();
    assert_eq!(text, "otter@127.0.0.1's password:");
    assert_eq!(password.reveal(), "otter");
    // What was kept is enough the next time.
    let opened = setup.core.open(&profile, kept).recv_blocking();
    opened.unwrap().unwrap();
    // The user gives up.
    let (result, asked) = setup.open(&profile, Credentials::default(), nothing);
    let error = result.err().unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Authentication);
    assert!(error.message.contains("127.0.0.1's password"), "{error}");
    assert_eq!(asked.lock().unwrap().len(), 1);
    setup.assert_all_gone();
}

#[test]
fn an_encrypted_key_asks_for_its_passphrase() {
    let Some(setup) = Setup::new("PasswordAuthentication no") else {
        return;
    };
    let key = test_conn().unwrap().join("id-encrypted");
    let profile = setup.profile("front", |ssh| {
        ssh.key_file = Some(key.display().to_string())
    });
    let (connection, asked) = setup.open(&profile, Credentials::default(), |_| Some("otter"));
    connection.unwrap();
    let asked = asked.lock().unwrap();
    let Some(Question::Ssh { text, .. }) = asked.iter().find(|asked| !is_host_key(asked)) else {
        panic!("{asked:?}")
    };
    assert!(text.contains("passphrase for key"), "{text}");
}

#[test]
fn jump_hosts_from_settings_and_configuration() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    // Named in the settings.
    let profile = setup.profile("127.0.0.1", |ssh| {
        ssh.port = Some(2222);
        ssh.user = Some("otter".into());
        ssh.jump_hosts = vec![format!("otter@127.0.0.1:{FRONT}")];
    });
    let (connection, asked) = setup.open(&profile, Credentials::default(), nothing);
    let connection = connection.unwrap();
    assert_eq!(
        asked
            .lock()
            .unwrap()
            .iter()
            .filter(|q| is_host_key(q))
            .count(),
        2
    );
    assert_cancel_works(connection.metadata());
    assert_eq!(setup.processes().len(), 2);
    drop(connection);
    setup.assert_all_gone();
    // Named in the user's own configuration.
    let profile = setup.profile("back", |_| {});
    let (connection, _) = setup.open(&profile, Credentials::default(), nothing);
    connection.unwrap();
    setup.assert_all_gone();
}

/// Two hosts ask for a password each. What is known for one must not go to
/// the other.
#[test]
fn a_password_only_goes_to_the_host_it_is_for() {
    let Some(setup) = Setup::new("PubkeyAuthentication no") else {
        return;
    };
    let config = setup.folder.path().join("config");
    let text = fs::read_to_string(&config).unwrap();
    // Told apart by their names.
    let text = text.replacen(
        "HostName 127.0.0.1\n Port 2222",
        "HostName localhost\n Port 2222",
        1,
    );
    fs::write(&config, text).unwrap();
    let mut credentials = Credentials::default();
    credentials
        .ssh
        .insert("otter@127.0.0.1's password:".into(), Password::new("otter"));
    let profile = setup.profile("back", |_| {});
    let (connection, asked) = setup.open(&profile, credentials, |_| Some("otter"));
    connection.unwrap();
    let asked = asked.lock().unwrap();
    let asked: Vec<_> = asked.iter().filter(|asked| !is_host_key(asked)).collect();
    let expected = Question::Ssh {
        text: "otter@localhost's password:".into(),
        refused: false,
    };
    assert_eq!(asked, [&expected]);
}

/// `ssh` asks for both with the same words, as it leaves out the port and the
/// name in the configuration.
#[test]
fn a_password_does_not_move_to_another_ssh_server() {
    let Some(setup) = Setup::new("PubkeyAuthentication no") else {
        return;
    };
    let old = setup.profile("front", |_| {});
    let text = "otter@127.0.0.1's password:";
    let mut known = Credentials::default();
    known.ssh.insert(text.into(), Password::new("old-secret"));
    let new = setup.profile("127.0.0.1", |ssh| ssh.port = Some(FRONT));
    let known = known.moved(&old.params, &new.params);

    let (prompts, asked) = Prompts::new();
    let prompts = prompts.explaining(Outdated {
        password: true,
        ssh: true,
    });
    let opened = setup.core.open_with(&new, known, Some(prompts));
    let prompt = asked.recv_blocking().unwrap();
    assert!(is_host_key(&prompt.question) && !prompt.is_outdated);
    prompt.accept();
    let prompt = asked.recv_blocking().unwrap();
    let question = (prompt.question.clone(), prompt.is_outdated);
    prompt.answer(Password::new("otter"));
    let connection = opened.recv_blocking().unwrap().unwrap();
    // Not refused, so the old one was never tried.
    let expected = Question::Ssh {
        text: text.into(),
        refused: false,
    };
    assert_eq!(question, (expected, true));
    assert!(asked.is_empty());
    assert_eq!(connection.credentials().ssh[text].reveal(), "otter");
}

#[test]
fn sockets_on_the_far_side() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    let mut profile = setup.profile("front", |_| {});
    profile.params.host = "/var/run/postgresql".into();
    // The second host is only tried if the first one isn't there.
    let (connection, _) = setup.open(&profile, Credentials::default(), nothing);
    if one_for_each_stream() {
        let error = connection.err().unwrap();
        assert_eq!(error.kind, ConnectErrorKind::Unsupported, "{error}");
        return;
    }
    let connection = connection.unwrap();
    let sql = "select inet_server_addr() is null";
    let rows = fetch(connection.metadata(), sql).unwrap();
    assert!(rows.iter().next().unwrap().bool(0));
}

#[test]
fn says_what_is_wrong_and_never_hangs() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    let fails = |profile: &ConnectionProfile, says: &str| {
        let started = Instant::now();
        let (result, _) = setup.open(profile, Credentials::default(), nothing);
        let error = result.err().unwrap();
        assert_eq!(error.kind, ConnectErrorKind::Unreachable, "{error}");
        assert!(error.message.contains(says), "{error}");
        assert!(started.elapsed() < Duration::from_secs(4));
        setup.assert_all_gone();
    };
    // The database isn't there.
    let mut profile = setup.profile("front", |_| {});
    profile.params.port = 1;
    fails(&profile, "can't reach the database: Connection refused");
    // The next host is tried through the same tunnel.
    profile.params.fallback_hosts = vec![otterbase_core::HostPort {
        host: "localhost".into(),
        port: 5432,
    }];
    let (connection, _) = setup.open(&profile, Credentials::default(), nothing);
    connection.unwrap();
    // The SSH server isn't there, or never says a word.
    let closed = setup.profile("front", |ssh| ssh.port = Some(1));
    fails(&closed, "Connection refused");
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let mut profile = setup.profile("front", |ssh| ssh.port = Some(port));
    profile.params.connect_timeout = Some(1);
    fails(&profile, "");
}

#[test]
fn a_broken_tunnel_is_noticed_and_set_up_again() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    let profile = setup.profile("front", |_| {});
    let (connection, _) = setup.open(&profile, Credentials::default(), nothing);
    let connection = connection.unwrap();
    let killed = setup.processes();
    for process in &killed {
        // SAFETY: ends a process this test started.
        unsafe { libc::kill(*process as i32, libc::SIGKILL) };
    }
    common::block_on(connection.metadata().closed());
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    assert_eq!(fetch(&session, "select 1").unwrap().len(), 1);
    assert_ne!(setup.processes(), killed);
}

#[test]
fn stopping_ends_ssh_at_any_moment() {
    let Some(setup) = Setup::with_key() else {
        return;
    };
    let profile = setup.profile("front", |_| {});
    // While the user is looking at a question.
    let (prompts, asked) = Prompts::new();
    let opening = setup
        .core
        .open_with(&profile, Credentials::default(), Some(prompts));
    let prompt = asked.recv_blocking().unwrap();
    assert_eq!(setup.processes().len(), 1);
    drop(opening);
    common::block_on(prompt.withdrawn());
    setup.assert_all_gone();
    // When the app quits, even if something still holds a session.
    let (connection, _) = setup.open(&profile, Credentials::default(), nothing);
    let connection = connection.unwrap();
    let line = fs::read(format!("/proc/{}/cmdline", setup.processes()[0])).unwrap();
    let line = String::from_utf8(line).unwrap();
    if one_for_each_stream() {
        assert!(!line.split('\0').any(|part| part == "-L"), "{line}");
        setup.core.shut_down();
        setup.assert_all_gone();
        return;
    }
    let mut parts = line.split('\0').skip_while(|part| *part != "-L");
    let socket = parts.nth(1).unwrap().split(':').next().unwrap();
    let folder = std::path::Path::new(socket).parent().unwrap();
    let mode = folder.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    setup.core.shut_down();
    setup.assert_all_gone();
    assert!(!folder.exists());
    drop(connection);
}
