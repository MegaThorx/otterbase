//! Keeping passwords, in memory and in a mock of the system's keychain that
//! has a bus of its own. The user's keychain is never touched.

use otterbase_core::{Credentials, Password, Remember};
use otterbase_store::{
    MemorySecrets, NoSecrets, SecretError, SecretKey, SecretKind, Secrets, Vault,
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
    let id = Uuid::new_v4();
    for (remember, now, after_restart) in [
        (Remember::Never, false, false),
        (Remember::Session, true, false),
        (Remember::Keychain, true, true),
    ] {
        let vault = Vault::new(keychain.clone());
        vault.keep(id, "a", remember, &credentials("x")).unwrap();
        let expected = |there: bool| match there {
            true => (credentials("x"), None),
            false => (Credentials::default(), None),
        };
        assert_eq!(vault.credentials(id, remember), expected(now));
        let vault = Vault::new(keychain.clone());
        assert_eq!(vault.credentials(id, remember), expected(after_restart));
        // An answer that is gone is removed.
        vault
            .keep(id, "a", remember, &Credentials::default())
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
fn without_a_keychain_passwords_last_until_the_app_quits() {
    let vault = Vault::new(Arc::new(NoSecrets));
    let id = Uuid::new_v4();
    assert!(!vault.has_keychain());
    let kept = vault.keep(id, "a", Remember::Keychain, &credentials("x"));
    assert_eq!(kept, Err(SecretError::Unavailable));
    let (known, _) = vault.credentials(id, Remember::Keychain);
    assert_eq!(known, credentials("x"));
    vault.forget(id, Remember::Keychain).unwrap();
    let (known, error) = vault.credentials(id, Remember::Keychain);
    assert_eq!(known, Credentials::default());
    assert_eq!(error, Some(SecretError::Unavailable));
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
