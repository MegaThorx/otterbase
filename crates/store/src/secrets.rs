use std::{
    collections::HashMap,
    fmt,
    sync::{Mutex, MutexGuard, PoisonError},
};

use otterbase_core::{Credentials, Password};
use uuid::Uuid;

/// Where passwords are kept.
///
/// Any of these may wait, for example for the user to unlock a keychain, so
/// never call them on the interface thread.
pub trait Secrets: Send + Sync {
    fn get(&self, key: SecretKey) -> Result<Option<Password>, SecretError>;

    fn set(&self, key: SecretKey, secret: &Password) -> Result<(), SecretError>;

    /// Removing what isn't there is fine.
    fn remove(&self, key: SecretKey) -> Result<(), SecretError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SecretKey {
    pub connection: Uuid,
    pub kind: SecretKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    Password,
    KeyPassphrase,
    SshPassphrase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretError(pub String);

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "The password store can't be used: {}", self.0)
    }
}

impl std::error::Error for SecretError {}

/// Everything needed to open a connection.
pub fn credentials(secrets: &dyn Secrets, connection: Uuid) -> Result<Credentials, SecretError> {
    let get = |kind| secrets.get(SecretKey { connection, kind });
    Ok(Credentials {
        password: get(SecretKind::Password)?,
        key_passphrase: get(SecretKind::KeyPassphrase)?,
        ssh_passphrase: get(SecretKind::SshPassphrase)?,
    })
}

/// Forgets everything when the app quits.
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<SecretKey, Password>>);

impl MemorySecrets {
    fn secrets(&self) -> MutexGuard<'_, HashMap<SecretKey, Password>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Secrets for MemorySecrets {
    fn get(&self, key: SecretKey) -> Result<Option<Password>, SecretError> {
        Ok(self.secrets().get(&key).cloned())
    }

    fn set(&self, key: SecretKey, secret: &Password) -> Result<(), SecretError> {
        self.secrets().insert(key, secret.clone());
        Ok(())
    }

    fn remove(&self, key: SecretKey) -> Result<(), SecretError> {
        self.secrets().remove(&key);
        Ok(())
    }
}
