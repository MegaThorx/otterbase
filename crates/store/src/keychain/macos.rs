use std::sync::{Mutex, PoisonError};

use otterbase_core::Password;
use security_framework::{
    base::Error,
    os::macos::keychain::SecKeychain,
    passwords::{
        PasswordOptions, delete_generic_password, generic_password, set_generic_password,
        set_generic_password_options,
    },
};

use crate::{SecretError, SecretKey, Secrets};

/// What the entries of Otterbase have in common. Never change it, or saved
/// passwords are lost.
const SERVICE: &str = "otterbase";

// From SecBase.h.
const NOT_AVAILABLE: i32 = -25291;
const AUTH_FAILED: i32 = -25293;
const NO_SUCH_KEYCHAIN: i32 = -25294;
const NOT_FOUND: i32 = -25300;
const NO_DEFAULT_KEYCHAIN: i32 = -25307;
const INTERACTION_NOT_ALLOWED: i32 = -25308;
const USER_CANCELED: i32 = -128;

/// The user's login keychain.
#[derive(Default)]
pub struct Keychain {
    /// Nobody is there who could unlock it.
    unattended: bool,
}

impl Keychain {
    /// Never asks anybody anything. A locked keychain is an error at once.
    pub fn unattended() -> Self {
        Self { unattended: true }
    }

    fn with<T>(&self, work: impl FnOnce() -> Result<T, Error>) -> Result<Option<T>, SecretError> {
        // It counts for the entire program, so one at a time.
        static QUIET: Mutex<()> = Mutex::new(());
        let result = if self.unattended {
            let _one = QUIET.lock().unwrap_or_else(PoisonError::into_inner);
            let _quiet = SecKeychain::disable_user_interaction().map_err(|e| explain(&e))?;
            work()
        } else {
            work()
        };
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(explain(&error)),
        }
    }
}

impl Secrets for Keychain {
    fn get(&self, key: SecretKey) -> Result<Option<Password>, SecretError> {
        let options = PasswordOptions::new_generic_password(SERVICE, &account(key));
        let Some(bytes) = self.with(|| generic_password(options))? else {
            return Ok(None);
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| SecretError::Other("an entry isn't text".into()))?;
        Ok(Some(Password::new(text)))
    }

    fn set(&self, key: SecretKey, label: &str, secret: &Password) -> Result<(), SecretError> {
        let account = account(key);
        let secret = secret.reveal().as_bytes();
        // The label is part of what is searched for, and a connection can be
        // renamed. So one that is there keeps its label.
        let options = PasswordOptions::new_generic_password(SERVICE, &account);
        let is_there = self.with(|| generic_password(options))?.is_some();
        self.with(|| {
            if is_there {
                return set_generic_password(SERVICE, &account, secret);
            }
            let mut options = PasswordOptions::new_generic_password(SERVICE, &account);
            options.set_label(label);
            set_generic_password_options(secret, options)
        })?;
        Ok(())
    }

    fn remove(&self, key: SecretKey) -> Result<(), SecretError> {
        self.with(|| delete_generic_password(SERVICE, &account(key)))?;
        Ok(())
    }
}

/// What an entry is found by. Never change it, or saved passwords are lost.
fn account(key: SecretKey) -> String {
    format!("{}/{}", key.connection, key.kind.name())
}

fn explain(error: &Error) -> SecretError {
    match error.code() {
        NOT_AVAILABLE | NO_SUCH_KEYCHAIN | NO_DEFAULT_KEYCHAIN => SecretError::Unavailable,
        AUTH_FAILED | INTERACTION_NOT_ALLOWED | USER_CANCELED => SecretError::Locked,
        code => {
            let text = error.message();
            let text = text.unwrap_or_else(|| format!("error {code}"));
            SecretError::Other(text.trim_end_matches('.').to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::SecretKind;

    /// Only where the keychain is made for tests, as on a build server.
    #[test]
    fn keeps_replaces_and_forgets() {
        if std::env::var_os("OTTERBASE_TEST_KEYCHAIN").is_none() {
            eprintln!("SKIPPED: OTTERBASE_TEST_KEYCHAIN is not set");
            return;
        }
        let key = SecretKey {
            connection: Uuid::new_v4(),
            kind: SecretKind::Password,
        };
        for keychain in [Keychain::default(), Keychain::unattended()] {
            assert_eq!(keychain.get(key), Ok(None));
            for (label, text) in [("one", "first"), ("two", "zweites „Wort“ 🦦")] {
                let secret = Password::new(text);
                keychain.set(key, label, &secret).unwrap();
                assert_eq!(keychain.get(key), Ok(Some(secret)));
            }
            keychain.remove(key).unwrap();
            keychain.remove(key).unwrap();
            assert_eq!(keychain.get(key), Ok(None));
        }
    }
}
