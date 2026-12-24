//! Keeping passwords, in memory and in a mock of the system's keychain that
//! has a bus of its own. The user's keychain is never touched.

use otterbase_core::{ConnectionParams, Credentials, Outdated, Password, Remember, SshSettings};
use otterbase_store::{
    Known, MemorySecrets, NoSecrets, SecretError, SecretKey, SecretKind, Secrets, Vault,
};
use std::sync::Arc;
use uuid::Uuid;

fn credentials(password: &str) -> Credentials {
    let mut credentials = Credentials::password(Some(Password::new(password)));
    credentials
        .ssh
        .insert("me@host's password:".into(), Password::new("ssh \" secret"));
    credentials
}

#[test]
fn what_is_kept_depends_on_the_choice() {
    let keychain = Arc::new(MemorySecrets::default());
    let (id, params) = (Uuid::new_v4(), ConnectionParams::default());
    for (remember, now, after_restart) in [
        (Remember::Never, false, false),
        (Remember::Session, true, false),
        (Remember::Keychain, true, true),
    ] {
        let vault = Vault::new(keychain.clone());
        vault
            .keep(id, "a", remember, &params, &credentials("x"))
            .unwrap();
        let expected = |there: bool| match there {
            true => Known {
                credentials: credentials("x"),
                ..Known::default()
            },
            false => Known::default(),
        };
        assert_eq!(vault.credentials(id, remember, &params), expected(now));
        let vault = Vault::new(keychain.clone());
        assert_eq!(
            vault.credentials(id, remember, &params),
            expected(after_restart)
        );
        // An answer that is gone is removed.
        vault
            .keep(id, "a", remember, &params, &Credentials::default())
            .unwrap();
        vault.forget(id, remember).unwrap();
        for kind in SecretKind::ALL {
            let key = SecretKey {
                connection: id,
                kind,
            };
            assert_eq!(keychain.get(key).unwrap(), None);
        }
    }
}

#[test]
fn what_is_kept_is_for_one_server() {
    let keychain = Arc::new(MemorySecrets::default());
    let vault = Vault::new(keychain.clone());
    let id = Uuid::new_v4();
    let ssh = |host: &str| ConnectionParams {
        ssh: Some(SshSettings {
            host: host.into(),
            ..SshSettings::default()
        }),
        ..ConnectionParams::default()
    };
    let (old, new) = (ssh("a"), ssh("b"));
    let keep = |params, credentials: &Credentials| {
        vault
            .keep(id, "a", Remember::Keychain, params, credentials)
            .unwrap();
    };
    keep(&old, &credentials("x"));
    let elsewhere = Known {
        outdated: Outdated {
            password: true,
            ssh: true,
        },
        ..Known::default()
    };
    // Also after a restart.
    for vault in [&vault, &Vault::new(keychain)] {
        let known = vault.credentials(id, Remember::Keychain, &new);
        assert_eq!(known, elsewhere);
    }
    // The new server wants no password, so the old one is still right for the
    // old server.
    keep(&new, &Credentials::default());
    let known = vault.credentials(id, Remember::Keychain, &old);
    assert_eq!(known.credentials, credentials("x"));
    keep(&new, &credentials("y"));
    let known = vault.credentials(id, Remember::Keychain, &new);
    assert_eq!(known.credentials, credentials("y"));
    let known = vault.credentials(id, Remember::Keychain, &old);
    assert_eq!(known, elsewhere);
}

#[test]
fn without_a_keychain_passwords_last_until_the_app_quits() {
    let vault = Vault::new(Arc::new(NoSecrets));
    let (id, params) = (Uuid::new_v4(), ConnectionParams::default());
    assert!(!vault.has_keychain());
    let kept = vault.keep(id, "a", Remember::Keychain, &params, &credentials("x"));
    assert_eq!(kept, Err(SecretError::Unavailable));
    let known = vault.credentials(id, Remember::Keychain, &params);
    assert_eq!(known.credentials, credentials("x"));
    vault.forget(id, Remember::Keychain).unwrap();
    let known = vault.credentials(id, Remember::Keychain, &params);
    assert_eq!(known.credentials, Credentials::default());
    assert_eq!(known.problem, Some(SecretError::Unavailable));
}

#[test]
fn the_password_for_mail_is_for_one_server() {
    let vault = Vault::new(Arc::new(MemorySecrets::default()));
    assert_eq!(vault.mail_password("a").unwrap(), None);
    let secret = Password::new("x");
    vault.keep_mail_password("a", Some(&secret)).unwrap();
    assert_eq!(vault.mail_password("a").unwrap(), Some(secret));
    assert_eq!(vault.mail_password("b").unwrap(), None);
    vault.keep_mail_password("a", None).unwrap();
    assert_eq!(vault.mail_password("a").unwrap(), None);
}

#[cfg(target_os = "linux")]
mod mock;

#[cfg(target_os = "linux")]
mod secret_service {
    use std::{
        io::{BufRead as _, BufReader},
        process::{Child, Command, Stdio},
    };

    use futures_lite::future::block_on;
    use otterbase_store::SecretService;

    use super::{mock, *};

    /// A bus where nothing is started by itself.
    struct Bus {
        daemon: Child,
        address: String,
        _folder: tempfile::TempDir,
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    fn bus() -> Option<Bus> {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("bus.conf");
        let text = format!(
            "<busconfig><type>session</type><listen>unix:dir={}</listen><auth>EXTERNAL</auth>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            folder.path().display()
        );
        std::fs::write(&config, text).unwrap();
        let started = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn();
        let Ok(mut daemon) = started else {
            eprintln!("SKIPPED: dbus-daemon isn't installed");
            return None;
        };
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Some(Bus {
            daemon,
            address: address.trim().to_owned(),
            _folder: folder,
        })
    }

    fn serve(bus: &Bus) -> (zbus::Connection, mock::Shared) {
        block_on(async {
            let builder = zbus::connection::Builder::address(bus.address.as_str());
            mock::serve(builder.build().await.unwrap()).await
        })
    }

    #[test]
    fn saves_finds_replaces_and_removes() {
        let Some(bus) = bus() else { return };
        let (_running, state) = serve(&bus);
        let keychain = SecretService::on_bus(&bus.address);
        assert!(keychain.is_available());
        let key = |kind| SecretKey {
            connection: Uuid::nil(),
            kind,
        };
        let password = key(SecretKind::Password);
        assert_eq!(keychain.get(password).unwrap(), None);
        keychain.remove(password).unwrap();
        for secret in ["one", "zwei 🦦 \n"] {
            let secret = Password::new(secret);
            keychain.set(password, "label", &secret).unwrap();
            assert_eq!(keychain.get(password).unwrap(), Some(secret));
        }
        assert_eq!(state.lock().unwrap().items.len(), 1);
        assert_eq!(keychain.get(key(SecretKind::Ssh)).unwrap(), None);
        keychain.remove(password).unwrap();
        assert_eq!(keychain.get(password).unwrap(), None);
    }

    #[test]
    fn a_locked_keychain_asks_to_be_unlocked() {
        let Some(bus) = bus() else { return };
        let (_running, state) = serve(&bus);
        let keychain = SecretService::on_bus(&bus.address);
        let key = SecretKey {
            connection: Uuid::nil(),
            kind: SecretKind::Password,
        };
        keychain.set(key, "a", &Password::new("x")).unwrap();
        {
            let mut state = state.lock().unwrap();
            (state.locked, state.dismiss) = (true, true);
        }
        assert_eq!(keychain.get(key), Err(SecretError::Locked));
        state.lock().unwrap().dismiss = false;
        assert_eq!(keychain.get(key).unwrap(), Some(Password::new("x")));
    }

    #[test]
    fn nobody_is_asked_when_nobody_is_there() {
        let Some(bus) = bus() else { return };
        let (_running, state) = serve(&bus);
        let keychain = SecretService::on_bus(&bus.address);
        let key = SecretKey {
            connection: Uuid::nil(),
            kind: SecretKind::Password,
        };
        keychain.set(key, "a", &Password::new("x")).unwrap();
        // Would be unlocked at once if anybody asked.
        state.lock().unwrap().locked = true;
        let alone = SecretService::on_bus(&bus.address).unattended();
        assert_eq!(alone.get(key), Err(SecretError::Locked));
        assert!(state.lock().unwrap().locked);
        state.lock().unwrap().locked = false;
        assert_eq!(alone.get(key).unwrap(), Some(Password::new("x")));
    }

    #[test]
    fn nothing_hangs_without_a_service_or_a_bus() {
        let Some(bus) = bus() else { return };
        let key = SecretKey {
            connection: Uuid::nil(),
            kind: SecretKind::Password,
        };
        for keychain in [
            SecretService::on_bus(&bus.address),
            SecretService::on_bus("unix:path=/nonexistent"),
        ] {
            assert!(!keychain.is_available());
            assert_eq!(keychain.get(key), Err(SecretError::Unavailable));
            let set = keychain.set(key, "a", &Password::new("x"));
            assert_eq!(set, Err(SecretError::Unavailable));
        }
    }
}
