use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use otterbase_core::{ConnectionParams, Credentials, Outdated, Password, Remember};
use serde::{Deserialize, Serialize};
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
    /// Of the server that sends mail. It belongs to no connection.
    Mail,
}

impl SecretKind {
    /// Those of a connection.
    pub const ALL: [Self; 3] = [Self::Password, Self::KeyPassphrase, Self::Ssh];

    /// Written into keychains, so it never changes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::KeyPassphrase => "key-passphrase",
            Self::Ssh => "ssh",
            Self::Mail => "mail",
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

    /// What is known about a connection that leads to `params`. What was kept
    /// for another server isn't returned, only that it is there.
    pub fn credentials(
        &self,
        connection: Uuid,
        remember: Remember,
        params: &ConnectionParams,
    ) -> Known {
        let mut known = Known::default();
        if remember == Remember::Never {
            return known;
        }
        let mut error = None;
        let mut get = |kind| {
            let key = SecretKey { connection, kind };
            // Whoever didn't unlock the keychain isn't asked for each secret.
            let remember = match error {
                Some(_) => Remember::Session,
                None => remember,
            };
            self.read(key, remember).unwrap_or_else(|problem| {
                error = Some(problem);
                None
            })
        };
        for kind in SecretKind::ALL {
            let Some(bound) = get(kind).and_then(|json| Bound::from_json(&json)) else {
                continue;
            };
            let is_outdated = bound.target != target(kind, params);
            let secret = (!is_outdated).then_some(Password::new(bound.secret));
            match kind {
                SecretKind::Password => {
                    known.credentials.password = secret;
                    known.outdated.password = is_outdated;
                }
                SecretKind::KeyPassphrase => known.credentials.key_passphrase = secret,
                SecretKind::Ssh => {
                    known.credentials.ssh =
                        secret.map_or_else(BTreeMap::new, |json| ssh_from_json(&json));
                    known.outdated.ssh = is_outdated;
                }
                SecretKind::Mail => {}
            }
        }
        known.problem = error;
        known
    }

    fn read(&self, key: SecretKey, remember: Remember) -> Result<Option<Password>, SecretError> {
        let known = self.memory.get(key)?;
        if known.is_some() || remember != Remember::Keychain {
            return Ok(known);
        }
        let found = self.keychain.get(key)?;
        if let Some(found) = &found {
            self.memory.set(key, "", found)?;
        }
        Ok(found)
    }

    /// Keeps the same secrets somewhere else, still for the same server.
    pub fn move_to(
        &self,
        connection: Uuid,
        name: &str,
        from: Remember,
        to: Remember,
    ) -> Result<(), SecretError> {
        let mut secrets = Vec::new();
        if from != Remember::Never && to != Remember::Never {
            for kind in SecretKind::ALL {
                let key = SecretKey { connection, kind };
                secrets.extend(self.read(key, from)?.map(|secret| (key, secret)));
            }
        }
        self.forget(connection, from)?;
        let mut result = Ok(());
        for (key, secret) in secrets {
            self.memory.set(key, "", &secret)?;
            if to == Remember::Keychain {
                let written = self.keychain.set(key, &label(name, key.kind), &secret);
                result = result.and(written);
            }
        }
        result
    }

    /// Replaces what is kept for a connection, together with the server in
    /// `params` that it is for. `name` is shown in the keychain. What is kept
    /// for another server only makes way for something new. Call
    /// [`Vault::move_to`] first if `remember` is different now.
    pub fn keep(
        &self,
        connection: Uuid,
        name: &str,
        remember: Remember,
        params: &ConnectionParams,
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
            let target = target(kind, params);
            let is_for_another = || {
                let before = before.as_ref().and_then(Bound::from_json);
                before.is_some_and(|before| before.target != target)
            };
            if secret.is_none() && remember != Remember::Never && is_for_another() {
                continue;
            }
            let secret = secret.map(|secret| {
                let secret = secret.reveal().to_owned();
                Bound { target, secret }.to_json()
            });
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
                Some(secret) => self.keychain.set(key, &label(name, kind), secret),
                None => self.keychain.remove(key),
            };
            result = result.and(written);
        }
        result
    }

    /// The password of the mail server that `target` names. One that was kept
    /// for another server is as good as none.
    pub fn mail_password(&self, target: &str) -> Result<Option<Password>, SecretError> {
        let kept = self.read(MAIL, Remember::Keychain)?;
        let bound = kept.and_then(|json| Bound::from_json(&json));
        let bound = bound.filter(|bound| bound.target == target);
        Ok(bound.map(|bound| Password::new(bound.secret)))
    }

    /// Keeps it in the keychain, where mails that nobody watches find it.
    /// `None` removes it.
    pub fn keep_mail_password(
        &self,
        target: &str,
        password: Option<&Password>,
    ) -> Result<(), SecretError> {
        self.memory.remove(MAIL)?;
        let Some(password) = password else {
            return self.keychain.remove(MAIL);
        };
        let bound = Bound {
            target: target.to_owned(),
            secret: password.reveal().to_owned(),
        };
        self.keychain
            .set(MAIL, "Otterbase: mail server", &bound.to_json())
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

const MAIL: SecretKey = SecretKey {
    connection: Uuid::nil(),
    kind: SecretKind::Mail,
};

/// What the user sees in the keychain's own window.
fn label(name: &str, kind: SecretKind) -> String {
    format!("Otterbase: {name} ({})", kind.name())
}

/// What a [`Vault`] knows.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Known {
    pub credentials: Credentials,
    /// What is kept, but for another server.
    pub outdated: Outdated,
    /// Why the keychain couldn't be read. The rest is what is known without.
    pub problem: Option<SecretError>,
}

/// How a secret is kept: in one piece with what it is for, so that no change
/// of the connection can ever separate them.
#[derive(Serialize, Deserialize)]
struct Bound {
    #[serde(rename = "for")]
    target: String,
    secret: String,
}

impl Bound {
    fn to_json(&self) -> Password {
        Password::new(serde_json::to_string(self).expect("strings"))
    }

    fn from_json(json: &Password) -> Option<Self> {
        serde_json::from_str(json.reveal()).ok()
    }
}

fn target(kind: SecretKind, params: &ConnectionParams) -> String {
    match kind {
        SecretKind::Password => params.password_target(),
        SecretKind::KeyPassphrase => params.tls.key_file.clone().unwrap_or_default(),
        SecretKind::Ssh => params.ssh_target(),
        SecretKind::Mail => String::new(),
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
