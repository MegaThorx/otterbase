use std::{collections::HashMap, time::Duration};

use futures_lite::future::block_on;
use oo7::dbus::{Collection, Error, Item, Service};
use otterbase_core::Password;
use zbus::{connection::Builder, fdo::DBusProxy};

use crate::{SecretError, SecretKey, Secrets};

const NAME: &str = "org.freedesktop.secrets";

/// Some keychains answer only once the user has unlocked them.
const TIMEOUT: Duration = Duration::from_secs(120);
/// With nobody there, no answer means that something hangs.
const TIMEOUT_UNATTENDED: Duration = Duration::from_secs(10);

/// A keychain reached over D-Bus.
///
/// Each call connects anew. That takes a few milliseconds, and a keychain that
/// was restarted in between is no special case.
#[derive(Default)]
pub struct SecretService {
    bus: Option<String>,
    /// Nobody is there who could unlock it.
    unattended: bool,
}

impl SecretService {
    /// Uses the bus at this address instead of the user's.
    pub fn on_bus(address: impl Into<String>) -> Self {
        Self {
            bus: Some(address.into()),
            ..Self::default()
        }
    }

    /// Never asks anybody anything. A locked keychain is an error at once.
    pub fn unattended(mut self) -> Self {
        self.unattended = true;
        self
    }

    async fn connect(&self) -> Result<zbus::Connection, SecretError> {
        let builder = match &self.bus {
            Some(address) => Builder::address(address.as_str()),
            None => Builder::session(),
        };
        // Without a bus there is no keychain either.
        let bus = builder
            .method_timeout(match self.unattended {
                true => TIMEOUT_UNATTENDED,
                false => TIMEOUT,
            })
            .build();
        bus.await.map_err(|_| SecretError::Unavailable)
    }

    /// The collection passwords go to, unlocked.
    async fn collection(&self) -> Result<Collection, SecretError> {
        let bus = self.connect().await?;
        if !is_there(&bus).await {
            return Err(SecretError::Unavailable);
        }
        let service = Service::new_with_connection(&bus).await.map_err(explain)?;
        if self.unattended {
            // Making or unlocking a collection would open a window.
            let collection = service.with_alias(Service::DEFAULT_COLLECTION).await;
            let collection = collection.map_err(explain)?;
            let collection = collection.ok_or(SecretError::Unavailable)?;
            return match collection.is_locked().await.map_err(explain)? {
                true => Err(SecretError::Locked),
                false => Ok(collection),
            };
        }
        let collection = service
            .with_alias_or_create(Service::DEFAULT_COLLECTION, "Login", None)
            .await
            .map_err(explain)?;
        if collection.is_locked().await.map_err(explain)? {
            collection.unlock(None).await.map_err(explain)?;
        }
        Ok(collection)
    }

    async fn items(&self, key: SecretKey) -> Result<Vec<Item>, SecretError> {
        let collection = self.collection().await?;
        collection
            .search_items(&attributes(key))
            .await
            .map_err(explain)
    }
}

impl Secrets for SecretService {
    fn get(&self, key: SecretKey) -> Result<Option<Password>, SecretError> {
        block_on(async {
            let Some(item) = self.items(key).await?.into_iter().next() else {
                return Ok(None);
            };
            if item.is_locked().await.map_err(explain)? {
                if self.unattended {
                    return Err(SecretError::Locked);
                }
                item.unlock(None).await.map_err(explain)?;
            }
            let secret = item.secret().await.map_err(explain)?;
            let text = std::str::from_utf8(secret.as_bytes())
                .map_err(|_| SecretError::Other("an entry isn't text".into()))?;
            Ok(Some(Password::new(text)))
        })
    }

    fn set(&self, key: SecretKey, label: &str, secret: &Password) -> Result<(), SecretError> {
        block_on(async {
            let collection = self.collection().await?;
            collection
                .create_item(label, &attributes(key), secret.reveal(), true, None)
                .await
                .map_err(explain)?;
            Ok(())
        })
    }

    fn remove(&self, key: SecretKey) -> Result<(), SecretError> {
        block_on(async {
            for item in self.items(key).await? {
                item.delete(None).await.map_err(explain)?;
            }
            Ok(())
        })
    }

    fn is_available(&self) -> bool {
        block_on(async {
            match self.connect().await {
                Ok(bus) => is_there(&bus).await,
                Err(_) => false,
            }
        })
    }
}

/// Whether a keychain runs or would be started when it is needed.
async fn is_there(bus: &zbus::Connection) -> bool {
    let Ok(names) = DBusProxy::new(bus).await else {
        return false;
    };
    let startable = names.list_activatable_names().await.unwrap_or_default();
    if startable.iter().any(|name| name.as_str() == NAME) {
        return true;
    }
    match NAME.try_into() {
        Ok(name) => names.name_has_owner(name).await.unwrap_or(false),
        Err(_) => false,
    }
}

/// What an entry is found by. Never change these, or saved passwords are lost.
fn attributes(key: SecretKey) -> HashMap<&'static str, String> {
    HashMap::from([
        ("application", "otterbase".to_owned()),
        ("connection", key.connection.to_string()),
        ("kind", key.kind.name().to_owned()),
    ])
}

fn explain(error: Error) -> SecretError {
    match error {
        Error::Dismissed => SecretError::Locked,
        Error::Service(oo7::dbus::ServiceError::IsLocked(_)) => SecretError::Locked,
        other => SecretError::Other(other.to_string().trim_end_matches('.').to_owned()),
    }
}
