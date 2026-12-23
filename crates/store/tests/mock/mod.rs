//! A keychain that forgets everything, on whatever bus it is told. It knows
//! just enough of the Secret Service protocol, and only the unencrypted form.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use zbus::{
    Connection, ObjectPath, ObjectServer, OwnedObjectPath, OwnedVariant, Type, Variant, fdo,
    interface,
};

const ROOT: &str = "/org/freedesktop/secrets";
const COLLECTION: &str = "/org/freedesktop/secrets/collection/login";

type Attributes = HashMap<String, String>;

#[derive(Default)]
pub struct State {
    next: u32,
    pub items: HashMap<OwnedObjectPath, Attributes>,
    pub locked: bool,
    /// Whether the user closes the window that asks to unlock it.
    pub dismiss: bool,
}

pub type Shared = Arc<Mutex<State>>;

#[derive(serde::Serialize, serde::Deserialize, Type)]
struct Secret {
    session: OwnedObjectPath,
    parameters: Vec<u8>,
    value: Vec<u8>,
    content_type: String,
}

fn path(text: &str) -> OwnedObjectPath {
    ObjectPath::try_from(text).unwrap().into()
}

fn nothing() -> OwnedObjectPath {
    path("/")
}

fn find(state: &State, attributes: &Attributes) -> Vec<OwnedObjectPath> {
    let fits = |item: &Attributes| {
        attributes
            .iter()
            .all(|(key, value)| item.get(key) == Some(value))
    };
    let items = state.items.iter().filter(|(_, item)| fits(item));
    items.map(|(path, _)| path.clone()).collect()
}

struct Service(Shared);

#[interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    async fn open_session(
        &self,
        algorithm: &str,
        _input: Variant<'_>,
    ) -> fdo::Result<(OwnedVariant, OwnedObjectPath)> {
        match algorithm {
            "plain" => Ok((
                Variant::from("").try_to_owned().unwrap(),
                path("/org/freedesktop/secrets/session/s1"),
            )),
            _ => Err(fdo::Error::NotSupported("plain only".into())),
        }
    }

    async fn search_items(
        &self,
        attributes: Attributes,
    ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        (find(&self.0.lock().unwrap(), &attributes), Vec::new())
    }

    async fn read_alias(&self, name: &str) -> OwnedObjectPath {
        match name {
            "default" => path(COLLECTION),
            _ => nothing(),
        }
    }

    async fn unlock(
        &self,
        objects: Vec<OwnedObjectPath>,
    ) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        match self.0.lock().unwrap().locked {
            true => (Vec::new(), path("/org/freedesktop/secrets/prompt/p1")),
            false => (objects, nothing()),
        }
    }

    #[zbus(property)]
    async fn collections(&self) -> Vec<OwnedObjectPath> {
        vec![path(COLLECTION)]
    }
}

struct Prompt(Shared);

#[interface(name = "org.freedesktop.Secret.Prompt")]
impl Prompt {
    async fn prompt(
        &self,
        _window: &str,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> fdo::Result<()> {
        let dismissed = {
            let mut state = self.0.lock().unwrap();
            state.locked = state.dismiss;
            state.dismiss
        };
        let unlocked: Vec<ObjectPath<'_>> = match dismissed {
            true => Vec::new(),
            false => vec![ObjectPath::try_from(COLLECTION).unwrap()],
        };
        Self::completed(&emitter, dismissed, Variant::from(unlocked)).await?;
        Ok(())
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        dismissed: bool,
        result: Variant<'_>,
    ) -> zbus::Result<()>;
}

struct Collection(Shared);

#[interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    async fn search_items(&self, attributes: Attributes) -> Vec<OwnedObjectPath> {
        find(&self.0.lock().unwrap(), &attributes)
    }

    async fn create_item(
        &self,
        properties: HashMap<String, OwnedVariant>,
        secret: Secret,
        replace: bool,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
        let property = |name: &str| {
            let value = properties.get(&format!("org.freedesktop.Secret.Item.{name}"));
            value.map(|value| value.try_clone().unwrap())
        };
        let attributes: Attributes = property("Attributes").unwrap().try_into().unwrap();
        let label: String = property("Label").unwrap().try_into().unwrap();
        let existing = find(&self.0.lock().unwrap(), &attributes);
        if replace {
            for item in existing {
                self.0.lock().unwrap().items.remove(&item);
                server.remove::<Item, _>(&item).await?;
            }
        }
        let item = {
            let mut state = self.0.lock().unwrap();
            state.next += 1;
            let item = path(&format!("{COLLECTION}/i{}", state.next));
            state.items.insert(item.clone(), attributes.clone());
            item
        };
        let object = Item {
            state: self.0.clone(),
            path: item.clone(),
            attributes,
            label,
            value: secret.value,
        };
        server.at(&item, object).await?;
        Ok((item, nothing()))
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        self.0.lock().unwrap().locked
    }

    #[zbus(property)]
    async fn label(&self) -> String {
        "Login".into()
    }
}

struct Item {
    state: Shared,
    path: OwnedObjectPath,
    attributes: Attributes,
    label: String,
    value: Vec<u8>,
}

#[interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    async fn get_secret(&self, session: OwnedObjectPath) -> (Secret,) {
        (Secret {
            session,
            parameters: Vec::new(),
            value: self.value.clone(),
            content_type: "text/plain".into(),
        },)
    }

    async fn delete(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<OwnedObjectPath> {
        self.state.lock().unwrap().items.remove(&self.path);
        let (server, path) = (server.clone(), self.path.clone());
        // Not while this very object is in use.
        std::thread::spawn(move || {
            futures_lite::future::block_on(server.remove::<Self, _>(&path)).unwrap();
        });
        Ok(nothing())
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        self.state.lock().unwrap().locked
    }

    #[zbus(property)]
    async fn attributes(&self) -> Attributes {
        self.attributes.clone()
    }

    #[zbus(property)]
    async fn label(&self) -> String {
        self.label.clone()
    }
}

/// Answers for as long as the connection is held.
pub async fn serve(bus: Connection) -> (Connection, Shared) {
    let state = Shared::default();
    let server = bus.object_server();
    server.at(ROOT, Service(state.clone())).await.unwrap();
    server
        .at(COLLECTION, Collection(state.clone()))
        .await
        .unwrap();
    server
        .at("/org/freedesktop/secrets/prompt/p1", Prompt(state.clone()))
        .await
        .unwrap();
    bus.request_name("org.freedesktop.secrets").await.unwrap();
    (bus, state)
}
