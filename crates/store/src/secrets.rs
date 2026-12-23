use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use otterbase_core::{Credentials, Password, Remember};
use uuid::Uuid;

/// Where passwords are kept.
///
/// Any of these may wait, for example for the user to unlock a keychain, so
/// never call them on the interface thread.
pub trait Secrets: Send + Sync {
    fn get(&self, key: SecretKey) -> Result<Option<Password>, SecretError>;

    /// `label` is what the user sees in the keychain's own window.
    fn set(&self, key: SecretKey, label: &str, secret: &Password) -> Result<(), SecretError>;

    /// Removing what isn't there is fine.
    fn remove(&self, key: SecretKey) -> Result<(), SecretError>;

    /// Whether there is any point in trying.
    fn is_available(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SecretKey {
    pub connection: Uuid,
    pub kind: SecretKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// Of the database.
    Password,
    /// Of the client certificate's key.
    KeyPassphrase,
    /// [`Credentials::ssh`] as JSON: passwords and passphrases by question.
    Ssh,
}

impl SecretKind {
    pub const ALL: [Self; 3] = [Self::Password, Self::KeyPassphrase, Self::Ssh];

    /// Written into keychains, so it never changes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::KeyPassphrase => "key-passphrase",
            Self::Ssh => "ssh",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// This system has no keychain, or none is running.
    Unavailable,
    /// The user didn't unlock it.
    Locked,
    /// Never holds a secret.
    Other(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("No system keychain was found."),
            Self::Locked => f.write_str("The system keychain stayed locked."),
            Self::Other(error) => write!(f, "The system keychain can't be used: {error}."),
        }
    }
}

impl std::error::Error for SecretError {}

/// Keeps the credentials of each connection for as long as its user wants.
#[derive(Clone)]
pub struct Vault {
    memory: Arc<MemorySecrets>,
    keychain: Arc<dyn Secrets>,
}

impl Vault {
    pub fn new(keychain: Arc<dyn Secrets>) -> Self {
        Self {
            memory: Arc::default(),
            keychain,
        }
    }

    pub fn has_keychain(&self) -> bool {
        self.keychain.is_available()
    }

    /// What is known about a connection. If the keychain can't be read, the
    /// error comes with whatever is known without it.
    pub fn credentials(
        &self,
        connection: Uuid,
        remember: Remember,
    ) -> (Credentials, Option<SecretError>) {
        if remember == Remember::Never {
            return (Credentials::default(), None);
        }
        let mut error = None;
        let mut get = |kind| {
            let key = SecretKey { connection, kind };
            let known = self.memory.get(key).ok().flatten();
            if known.is_some() || remember != Remember::Keychain || error.is_some() {
                return known;
            }
            match self.keychain.get(key) {
                Ok(found) => {
                    if let Some(found) = &found {
                        let _ = self.memory.set(key, "", found);
                    }
                    found
                }
                Err(problem) => {
                    error = Some(problem);
                    None
                }
            }
        };
        let credentials = Credentials {
            password: get(SecretKind::Password),
            key_passphrase: get(SecretKind::KeyPassphrase),
            ssh: get(SecretKind::Ssh).map_or_else(BTreeMap::new, |json| ssh_from_json(&json)),
        };
        (credentials, error)
    }

    /// Replaces what is kept for a connection. `name` is shown in the
    /// keychain. Call [`Vault::forget`] first if `remember` is different now.
    pub fn keep(
        &self,
        connection: Uuid,
        name: &str,
        remember: Remember,
        credentials: &Credentials,
    ) -> Result<(), SecretError> {
        let secrets = [
            (SecretKind::Password, credentials.password.clone()),
            (
                SecretKind::KeyPassphrase,
                credentials.key_passphrase.clone(),
            ),
            (SecretKind::Ssh, ssh_to_json(&credentials.ssh)),
        ];
        let mut result = Ok(());
        for (kind, secret) in secrets {
            let key = SecretKey { connection, kind };
            let before = self.memory.get(key)?;
            match &secret {
                Some(secret) if remember != Remember::Never => self.memory.set(key, "", secret)?,
                _ => self.memory.remove(key)?,
            }
            // Asking the keychain for nothing could still make it ask the
            // user to unlock it.
            if remember != Remember::Keychain || before == secret {
                continue;
            }
            let written = match &secret {
                Some(secret) => {
                    let label = format!("Otterbase: {name} ({})", kind.name());
                    self.keychain.set(key, &label, secret)
                }
                None => self.keychain.remove(key),
            };
            result = result.and(written);
        }
        result
    }

    /// Removes everything, also from the keychain if `remembered` says that
    /// something can be there.
    pub fn forget(&self, connection: Uuid, remembered: Remember) -> Result<(), SecretError> {
        let mut result = Ok(());
        for kind in SecretKind::ALL {
            let key = SecretKey { connection, kind };
            self.memory.remove(key)?;
            if remembered == Remember::Keychain {
                result = result.and(self.keychain.remove(key));
            }
        }
        match result {
            // Without a keychain nothing is left in it.
            Err(SecretError::Unavailable) => Ok(()),
            result => result,
        }
    }
}

fn ssh_to_json(answers: &BTreeMap<String, Password>) -> Option<Password> {
    let answers: BTreeMap<_, _> = answers
        .iter()
        .map(|(question, answer)| (question, answer.reveal()))
        .collect();
    match answers.is_empty() {
        true => None,
        false => serde_json::to_string(&answers).ok().map(Password::new),
    }
}

fn ssh_from_json(json: &Password) -> BTreeMap<String, Password> {
    let answers: BTreeMap<String, String> = serde_json::from_str(json.reveal()).unwrap_or_default();
    answers
        .into_iter()
        .map(|(question, answer)| (question, Password::new(answer)))
        .collect()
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

    fn set(&self, key: SecretKey, _: &str, secret: &Password) -> Result<(), SecretError> {
        self.secrets().insert(key, secret.clone());
        Ok(())
    }

    fn remove(&self, key: SecretKey) -> Result<(), SecretError> {
        self.secrets().remove(&key);
        Ok(())
    }
}

/// Stands in where there is no keychain.
pub struct NoSecrets;

impl Secrets for NoSecrets {
    fn get(&self, _: SecretKey) -> Result<Option<Password>, SecretError> {
        Err(SecretError::Unavailable)
    }

    fn set(&self, _: SecretKey, _: &str, _: &Password) -> Result<(), SecretError> {
        Err(SecretError::Unavailable)
    }

    fn remove(&self, _: SecretKey) -> Result<(), SecretError> {
        Err(SecretError::Unavailable)
    }

    fn is_available(&self) -> bool {
        false
    }
}
