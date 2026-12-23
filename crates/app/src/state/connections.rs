//! The saved connections and which of them are open.

use std::{collections::HashMap, rc::Rc, sync::Arc};

use async_channel::{Receiver, Sender, bounded};
use gpui_kit::{AppContext as _, Context, EventEmitter, Task};
use otterbase_core::{
    ConnectError, ConnectErrorKind, Connection, ConnectionProfile, Core, Password,
};
use otterbase_store::{SecretKey, SecretKind, Secrets, Store, credentials};
use uuid::Uuid;

use super::notices;

type Opened = Result<Connection, ConnectError>;

pub struct Connections {
    core: Rc<Core>,
    store: Store,
    secrets: Arc<dyn Secrets>,
    profiles: Vec<ConnectionProfile>,
    status: HashMap<Uuid, Status>,
    active: Option<Uuid>,
    /// Other databases on the server of a saved connection.
    databases: HashMap<Uuid, OtherDatabase>,
}

/// A connection that is like another one except for the database, and uses
/// its password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtherDatabase {
    pub parent: Uuid,
    pub name: String,
}

/// What isn't in the map is closed.
enum Status {
    Connecting {
        waiting: Vec<Sender<Opened>>,
        _work: Task<()>,
    },
    Open {
        connection: Connection,
        _watch: Task<()>,
    },
    Failed(ConnectError),
}

/// A summary of a connection's status, for drawing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Closed,
    Connecting,
    Open,
    Failed(ConnectError),
}

#[derive(Clone, Debug)]
pub enum ConnectionsEvent {
    /// The list, a profile, a status, or the active connection is different.
    Changed,
    Opened(Uuid),
    Failed(Uuid, ConnectError),
    /// Sessions of it must not be used any longer. `lost` means nobody asked
    /// for it.
    Closed {
        id: Uuid,
        lost: bool,
    },
}

impl EventEmitter<ConnectionsEvent> for Connections {}

impl Connections {
    pub(super) fn new(core: Rc<Core>, store: Store, secrets: Arc<dyn Secrets>) -> Self {
        Self {
            core,
            store,
            secrets,
            profiles: Vec::new(),
            status: HashMap::new(),
            active: None,
            databases: HashMap::new(),
        }
    }

    fn first(&self) -> Option<Uuid> {
        self.profiles().next().map(|profile| profile.id)
    }

    /// In the order the user gave them.
    pub fn profiles(&self) -> impl Iterator<Item = &ConnectionProfile> {
        self.profiles.iter()
    }

    pub fn profile(&self, id: Uuid) -> Option<&ConnectionProfile> {
        self.profiles().find(|profile| profile.id == id)
    }

    /// The connections to other databases of this one's server.
    pub fn databases(&self, parent: Uuid) -> impl Iterator<Item = (&str, Uuid)> {
        let databases = self.databases.iter();
        databases
            .filter(move |(_, database)| database.parent == parent)
            .map(|(id, database)| (database.name.as_str(), *id))
    }

    pub fn other_databases(&self) -> &HashMap<Uuid, OtherDatabase> {
        &self.databases
    }

    /// The saved connection behind this one, usually itself.
    pub fn base(&self, id: Uuid) -> Uuid {
        self.databases
            .get(&id)
            .map_or(id, |database| database.parent)
    }

    /// The connection to another database on the server of `parent`. It isn't
    /// saved in the list of connections.
    pub fn add_database(
        &mut self,
        parent: Uuid,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        let known = self.databases(parent).find(|(other, _)| *other == name);
        if let Some((_, id)) = known {
            return Some(id);
        }
        let database = OtherDatabase {
            parent,
            name: name.to_owned(),
        };
        let id = Uuid::new_v4();
        self.restore_database(id, database, cx).then_some(id)
    }

    /// Brings back one from an earlier run. False if its connection is gone.
    pub fn restore_database(
        &mut self,
        id: Uuid,
        database: OtherDatabase,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(parent) = self.profile(database.parent) else {
            return false;
        };
        let profile = for_database(parent, id, &database.name);
        self.databases.insert(id, database);
        self.put(profile, cx);
        true
    }

    pub fn state(&self, id: Uuid) -> ConnectionState {
        match self.status.get(&id) {
            None => ConnectionState::Closed,
            Some(Status::Connecting { .. }) => ConnectionState::Connecting,
            Some(Status::Open { .. }) => ConnectionState::Open,
            Some(Status::Failed(error)) => ConnectionState::Failed(error.clone()),
        }
    }

    pub fn connection(&self, id: Uuid) -> Option<&Connection> {
        match self.status.get(&id) {
            Some(Status::Open { connection, .. }) => Some(connection),
            _ => None,
        }
    }

    /// The connection the user works with right now, open or not. New tabs
    /// use it.
    pub fn active(&self) -> Option<Uuid> {
        self.active
    }

    pub fn set_active(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.active != Some(id) && self.profile(id).is_some() {
            self.active = Some(id);
            cx.emit(ConnectionsEvent::Changed);
        }
    }

    /// Takes over what was saved, at start.
    pub fn load(&mut self, profiles: Vec<ConnectionProfile>, cx: &mut Context<Self>) {
        self.profiles = profiles;
        self.active = self.first();
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Adds a connection, or changes one. An open connection keeps its old
    /// settings until it is opened again.
    pub fn save(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        if !self.databases.contains_key(&profile.id) {
            notices::report(self.store.connections().save(&profile), cx);
        }
        self.put(profile, cx);
    }

    /// Adds a connection that is gone after this run, such as the one from
    /// `OTTERBASE_URL`.
    pub fn add_temporary(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        self.put(profile, cx);
    }

    fn put(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        for other in &mut self.profiles {
            let database = self.databases.get(&other.id);
            if let Some(database) = database.filter(|database| database.parent == profile.id) {
                *other = for_database(&profile, other.id, &database.name);
            }
        }
        match self.profiles.iter_mut().find(|old| old.id == profile.id) {
            Some(old) => *old = profile,
            None => self.profiles.push(profile),
        }
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Forgets a connection and its passwords.
    pub fn remove(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let others: Vec<_> = self.databases(id).map(|(_, id)| id).collect();
        for id in others.into_iter().chain([id]) {
            self.close(id, cx);
            self.databases.remove(&id);
            self.profiles.retain(|profile| profile.id != id);
        }
        if self.active.is_some_and(|id| self.profile(id).is_none()) {
            self.active = self.first();
        }
        notices::report(self.store.connections().delete(id), cx);
        let secrets = self.secrets.clone();
        let removed = cx.background_spawn(async move {
            [
                SecretKind::Password,
                SecretKind::KeyPassphrase,
                SecretKind::SshPassphrase,
            ]
            .into_iter()
            .try_for_each(|kind| {
                secrets.remove(SecretKey {
                    connection: id,
                    kind,
                })
            })
        });
        cx.spawn(async move |this, cx| {
            if let Err(error) = removed.await {
                let title = "The password is still stored";
                let _ = this.update(cx, |_, cx| notices::error(title, error.to_string(), cx));
            }
        })
        .detach();
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Keeps a password, then opens the connection with it.
    pub fn open_with_password(&mut self, id: Uuid, password: Password, cx: &mut Context<Self>) {
        let secrets = self.secrets.clone();
        let key = SecretKey {
            connection: self.base(id),
            kind: SecretKind::Password,
        };
        let stored = cx.background_spawn(async move { secrets.set(key, &password) });
        cx.spawn(async move |this, cx| {
            let result = stored.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => drop(this.open(id, cx)),
                Err(error) => notices::error("The password can't be kept", error.to_string(), cx),
            });
        })
        .detach();
    }

    /// Opens a connection, unless it is open already. Everyone who asks gets
    /// the same one. Whoever only wants it open can ignore the receiver:
    /// failures are shown to the user anyway.
    pub fn open(&mut self, id: Uuid, cx: &mut Context<Self>) -> Receiver<Opened> {
        let (tx, rx) = bounded(1);
        match self.status.get_mut(&id) {
            Some(Status::Open { connection, .. }) => {
                let _ = tx.try_send(Ok(connection.clone()));
                return rx;
            }
            Some(Status::Connecting { waiting, .. }) => {
                waiting.push(tx);
                return rx;
            }
            Some(Status::Failed(_)) | None => {}
        }
        // Without a profile `tx` is dropped, and whoever waits hears that.
        let Some(profile) = self.profile(id).cloned() else {
            return rx;
        };
        let secrets = self.secrets.clone();
        let base = self.base(id);
        let credentials = cx.background_spawn(async move { credentials(&*secrets, base) });
        let core = self.core.clone();
        let work = cx.spawn(async move |this, cx| {
            let result = match credentials.await {
                Ok(credentials) => {
                    let pending = core.open(&profile, credentials);
                    let stopped = |_| Err(server_error("Connecting stopped unexpectedly."));
                    pending.recv().await.unwrap_or_else(stopped)
                }
                Err(error) => Err(server_error(&error.to_string())),
            };
            let _ = this.update(cx, |this, cx| this.finish(id, result, cx));
        });
        let connecting = Status::Connecting {
            waiting: vec![tx],
            _work: work,
        };
        self.status.insert(id, connecting);
        cx.emit(ConnectionsEvent::Changed);
        rx
    }

    fn finish(&mut self, id: Uuid, result: Opened, cx: &mut Context<Self>) {
        let status = match &result {
            Ok(connection) => Status::Open {
                connection: connection.clone(),
                _watch: Self::watch(id, connection, cx),
            },
            Err(error) => Status::Failed(error.clone()),
        };
        if let Some(Status::Connecting { waiting, .. }) = self.status.insert(id, status) {
            for waiter in waiting {
                let _ = waiter.try_send(result.clone());
            }
        }
        cx.emit(match result {
            Ok(_) => ConnectionsEvent::Opened(id),
            Err(error) => ConnectionsEvent::Failed(id, error),
        });
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Notices when the server hangs up.
    fn watch(id: Uuid, connection: &Connection, cx: &mut Context<Self>) -> Task<()> {
        let metadata = connection.metadata().clone();
        cx.spawn(async move |this, cx| {
            metadata.closed().await;
            let _ = this.update(cx, |this, cx| {
                this.status.remove(&id);
                cx.emit(ConnectionsEvent::Closed { id, lost: true });
                cx.emit(ConnectionsEvent::Changed);
            });
        })
    }

    /// Closes a connection, or stops opening it.
    pub fn close(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.status.remove(&id).is_some() {
            cx.emit(ConnectionsEvent::Closed { id, lost: false });
            cx.emit(ConnectionsEvent::Changed);
        }
    }
}

fn for_database(parent: &ConnectionProfile, id: Uuid, database: &str) -> ConnectionProfile {
    let mut profile = parent.clone();
    profile.id = id;
    profile.name = format!("{} / {database}", parent.name);
    profile.params.database = database.to_owned();
    profile
}

fn server_error(message: &str) -> ConnectError {
    ConnectError::new(ConnectErrorKind::Server, message)
}
