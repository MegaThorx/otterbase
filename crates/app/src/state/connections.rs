//! The saved connections, their folders, and which of them are open.

use std::{collections::HashMap, rc::Rc, time::Duration};

use async_channel::{Receiver, Sender, bounded};
use gpui_kit::{AppContext as _, AsyncApp, Context, EventEmitter, Task, WeakEntity};
use otterbase_core::{
    Capabilities, ConnectError, ConnectErrorKind, Connection, ConnectionParams, ConnectionProfile,
    Core, Credentials, Dialect, Pending, Prompt, Prompts, Remember,
    driver::{self, Outside},
};
use otterbase_store::{Folder, Known, SecretError, Store, Vault};
use uuid::Uuid;

use super::notices;

pub type Opened = Result<Connection, ConnectError>;

/// Seconds to wait before each attempt to get a lost connection back. The last
/// one follows after about five minutes.
const RECONNECT_AFTER: [u64; 12] = [0, 1, 2, 5, 10, 20, 30, 30, 45, 45, 60, 60];

pub struct Connections {
    core: Rc<Core>,
    store: Store,
    vault: Vault,
    /// `None` until it is known.
    has_keychain: Option<bool>,
    profiles: Vec<ConnectionProfile>,
    folders: Vec<Folder>,
    /// Those that aren't in the store.
    temporary: Vec<Uuid>,
    status: HashMap<Uuid, Status>,
    active: Option<Uuid>,
    /// Other databases on the server of a saved connection.
    databases: HashMap<Uuid, OtherDatabase>,
    prompts: Prompts,
    /// Taken by whoever shows them to the user.
    asked: Option<Receiver<Prompt>>,
    /// Closes when the last work on the passwords of a connection is done.
    vault_work: HashMap<Uuid, Receiver<()>>,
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
        _busy: super::work::Work,
    },
    Open {
        connection: Connection,
        _watch: Task<()>,
        /// Looks after the files, if it has some.
        _files: Option<Task<()>>,
    },
    /// It was open, and nobody asked for it to end.
    Reconnecting {
        credentials: Credentials,
        /// Where these lead to.
        params: Box<ConnectionParams>,
        _work: Task<()>,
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
    /// The database changed, and not through the app's own statements alone.
    Outside {
        id: Uuid,
        /// Not only rows.
        tables: bool,
        /// Certainly not by the app.
        by_others: bool,
    },
}

impl EventEmitter<ConnectionsEvent> for Connections {}

impl Connections {
    pub(super) fn new(core: Rc<Core>, store: Store, vault: Vault, cx: &mut Context<Self>) -> Self {
        let (prompts, asked) = Prompts::new();
        let probe = vault.clone();
        let has_keychain = cx.background_spawn(async move { probe.has_keychain() });
        cx.spawn(async move |this, cx| {
            let has_keychain = has_keychain.await;
            let _ = this.update(cx, |this, _| this.has_keychain = Some(has_keychain));
        })
        .detach();
        Self {
            core,
            store,
            vault,
            has_keychain: None,
            profiles: Vec::new(),
            folders: Vec::new(),
            temporary: Vec::new(),
            status: HashMap::new(),
            active: None,
            databases: HashMap::new(),
            prompts,
            asked: Some(asked),
            vault_work: HashMap::new(),
        }
    }

    /// The questions that come up while connections are opened. There is only
    /// one receiver.
    pub fn take_prompts(&mut self) -> Option<Receiver<Prompt>> {
        self.asked.take()
    }

    /// For passwords that belong to no connection.
    pub fn vault(&self) -> Vault {
        self.vault.clone()
    }

    /// Whether this system can keep passwords. Assumed until it is known.
    pub fn has_keychain(&self) -> bool {
        self.has_keychain.unwrap_or(true)
    }

    fn first(&self) -> Option<Uuid> {
        let mut ids = self.profiles().map(|profile| profile.id);
        ids.find(|id| self.base(*id) == *id)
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
    /// saved in the list of connections. Everything but the database is as in
    /// `parent`, also after that changes, and it uses the same passwords.
    pub fn add_database(
        &mut self,
        parent: Uuid,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        let parent = self.base(parent);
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
            Some(Status::Connecting { .. } | Status::Reconnecting { .. }) => {
                ConnectionState::Connecting
            }
            Some(Status::Open { .. }) => ConnectionState::Open,
            Some(Status::Failed(error)) => ConnectionState::Failed(error.clone()),
        }
    }

    /// Whether it was lost and is being opened again by itself.
    pub fn is_reconnecting(&self, id: Uuid) -> bool {
        matches!(self.status.get(&id), Some(Status::Reconnecting { .. }))
    }

    pub fn connection(&self, id: Uuid) -> Option<&Connection> {
        match self.status.get(&id) {
            Some(Status::Open { connection, .. }) => Some(connection),
            _ => None,
        }
    }

    /// How SQL for a connection is written, which is known before it is open.
    pub fn dialect(&self, id: Uuid) -> Option<&'static dyn Dialect> {
        let driver = driver::by_id(&self.profile(id)?.params.driver)?;
        Some(driver.dialect())
    }

    /// Whether a server supports something of [`driver::Driver::administration`].
    /// Before it is connected, only the kind of database can rule it out.
    pub fn can_administrate(&self, id: Uuid, supports: impl Fn(&Capabilities) -> bool) -> bool {
        if let Some(open) = self.connection(id) {
            return supports(open.capabilities());
        }
        let driver = self.profile(id).map(|profile| &profile.params.driver);
        let driver = driver.and_then(|id| driver::by_id(id));
        driver.is_some_and(|driver| driver.administration().is_some())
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
    pub fn load(
        &mut self,
        profiles: Vec<ConnectionProfile>,
        folders: Vec<Folder>,
        cx: &mut Context<Self>,
    ) {
        self.profiles = profiles;
        self.folders = folders;
        self.active = self.first();
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Adds a connection, or changes one. An open connection keeps its old
    /// settings until it is opened again.
    pub fn save(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        self.save_with(profile, Credentials::default(), cx);
    }

    /// Like [`Self::save`], with passwords the user typed. They are kept where
    /// the profile says, and what isn't among them stays as it was.
    pub fn save_with(
        &mut self,
        profile: ConnectionProfile,
        given: Credentials,
        cx: &mut Context<Self>,
    ) {
        // Those are always like the connection they belong to.
        if self.databases.contains_key(&profile.id) {
            return;
        }
        notices::report(self.store.connections().save(&profile), cx);
        self.temporary.retain(|id| *id != profile.id);
        let (id, name, remember) = (profile.id, profile.name.clone(), profile.remember);
        let params = profile.params.clone();
        let before = self.profile(id).map(|old| old.remember);
        self.put(profile, cx);
        if given == Credentials::default() && before.is_none_or(|before| before == remember) {
            return;
        }
        let open = self.connection(id);
        let open = open.and_then(|open| open_credentials(open, &params));
        let moved = self.with_vault(id, cx, move |vault, id| {
            let moved = match before.filter(|before| *before != remember) {
                Some(before) => vault.move_to(id, &name, before, remember),
                None => Ok(()),
            };
            let known =
                open.unwrap_or_else(|| vault.credentials(id, remember, &params).credentials);
            let kept = vault.keep(id, &name, remember, &params, &merge(given, known));
            moved.and(kept)
        });
        self.report_vault(moved, cx);
    }

    /// Changes only how long passwords are kept, for all databases of the server.
    pub fn set_remember(&mut self, id: Uuid, remember: Remember, cx: &mut Context<Self>) {
        let profile = self.profile(self.base(id)).cloned();
        if let Some(profile) = profile.filter(|profile| profile.remember != remember) {
            self.save(
                ConnectionProfile {
                    remember,
                    ..profile
                },
                cx,
            );
        }
    }

    /// Works with the passwords of one connection on another thread, as a
    /// keychain can wait for the user. For each connection this happens in
    /// order, so that an old password never overwrites a new one. Other
    /// databases of a server have those of the connection they belong to,
    /// whose id `work` gets.
    fn with_vault<T: Send + 'static>(
        &mut self,
        id: Uuid,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Vault, Uuid) -> T + Send + 'static,
    ) -> Task<T> {
        let id = self.base(id);
        let (done, next) = bounded::<()>(1);
        let before = self.vault_work.insert(id, next);
        let vault = self.vault.clone();
        cx.background_spawn(async move {
            if let Some(before) = before {
                let _ = before.recv().await;
            }
            let result = work(&vault, id);
            drop(done);
            result
        })
    }

    /// Tells the user if passwords couldn't be kept. Whoever has no keychain
    /// knows that already.
    fn report_vault(&self, work: Task<Result<(), SecretError>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| match work.await {
            Ok(()) | Err(SecretError::Unavailable) => {}
            Err(error) => {
                let title = "The password isn't saved";
                let message = format!("{error} It is kept until Otterbase quits.");
                let _ = this.update(cx, |_, cx| notices::error(title, message, cx));
            }
        })
        .detach();
    }

    /// Adds a connection that is gone after this run, such as the one from
    /// `OTTERBASE_URL`.
    pub fn add_temporary(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        self.temporary.push(profile.id);
        self.put(profile, cx);
    }

    pub fn is_temporary(&self, id: Uuid) -> bool {
        self.temporary.contains(&self.base(id))
    }

    fn put(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        self.update_databases(&profile);
        match self.profiles.iter_mut().find(|old| old.id == profile.id) {
            Some(old) => *old = profile,
            None => self.profiles.push(profile),
        }
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Other databases of its server are always like the connection itself.
    fn update_databases(&mut self, base: &ConnectionProfile) {
        for other in &mut self.profiles {
            let database = self.databases.get(&other.id);
            if let Some(database) = database.filter(|database| database.parent == base.id) {
                *other = for_database(base, other.id, &database.name);
            }
        }
    }

    /// What opened another database of the same server, so that nobody is
    /// asked twice, even if passwords are never kept.
    fn credentials_of_server(&self, id: Uuid, params: &ConnectionParams) -> Credentials {
        let base = self.base(id);
        let others = self.databases(base).map(|(_, id)| id);
        let mut others = [base]
            .into_iter()
            .chain(others)
            .filter(|other| *other != id);
        others
            .find_map(|other| open_credentials(self.connection(other)?, params))
            .unwrap_or_default()
    }

    /// Forgets a connection and its passwords.
    pub fn remove(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let others: Vec<_> = self.databases(id).map(|(_, id)| id).collect();
        for id in others.iter().copied().chain([id]) {
            self.close(id, cx);
        }
        self.forget_passwords(id, cx);
        self.databases.retain(|_, database| database.parent != id);
        self.profiles
            .retain(|profile| profile.id != id && !others.contains(&profile.id));
        if self.active.is_some_and(|id| self.profile(id).is_none()) {
            self.active = self.first();
        }
        notices::report(self.store.connections().delete(id), cx);
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Removes the passwords of a connection from wherever they are kept.
    pub fn forget_passwords(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(remember) = self.profile(id).map(|profile| profile.remember) else {
            return;
        };
        let removed = self.with_vault(id, cx, move |vault, id| vault.forget(id, remember));
        cx.spawn(async move |this, cx| {
            if let Err(error) = removed.await {
                let title = "The password is still stored";
                let _ = this.update(cx, |_, cx| notices::error(title, error.to_string(), cx));
            }
        })
        .detach();
    }

    /// In the order the user gave them. Those whose parent is gone are at the
    /// top.
    pub fn folders(&self) -> impl Iterator<Item = &Folder> {
        self.folders.iter()
    }

    pub fn folder(&self, id: Uuid) -> Option<&Folder> {
        self.folders().find(|folder| folder.id == id)
    }

    /// The folder this one is in, if there still is one.
    pub fn parent(&self, folder: &Folder) -> Option<Uuid> {
        let parent = folder.parent?;
        self.folder(parent).map(|parent| parent.id)
    }

    /// Whether `folder` is `ancestor` or somewhere inside it.
    pub fn is_inside(&self, folder: Uuid, ancestor: Uuid) -> bool {
        // Bounded, in case a damaged file has folders in a circle.
        let mut at = Some(folder);
        for _ in 0..=self.folders.len() {
            match at {
                Some(id) if id == ancestor => return true,
                Some(id) => at = self.folder(id).and_then(|folder| folder.parent),
                None => return false,
            }
        }
        true
    }

    /// Adds a folder, or renames it.
    pub fn save_folder(&mut self, folder: Folder, cx: &mut Context<Self>) {
        notices::report(self.store.connections().save_folder(&folder), cx);
        match self.folders.iter_mut().find(|old| old.id == folder.id) {
            Some(old) => *old = folder,
            None => self.folders.push(folder),
        }
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Removes a folder. What is in it moves to where the folder was.
    pub fn remove_folder(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(parent) = self.folder(id).map(|folder| folder.parent) else {
            return;
        };
        let connections = self.store.connections();
        for folder in self.folders.iter_mut().filter(|f| f.parent == Some(id)) {
            folder.parent = parent;
            notices::report(connections.save_folder(folder), cx);
        }
        for profile in self.profiles.iter_mut().filter(|p| p.folder == Some(id)) {
            profile.folder = parent;
            let is_saved = !self.temporary.contains(&profile.id);
            if is_saved && !self.databases.contains_key(&profile.id) {
                notices::report(connections.save(profile), cx);
            }
        }
        self.folders.retain(|folder| folder.id != id);
        notices::report(connections.delete_folder(id), cx);
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Puts a connection into a folder, before another connection or at the
    /// end.
    pub fn move_connection(
        &mut self,
        id: Uuid,
        folder: Option<Uuid>,
        before: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.profiles.iter().position(|p| p.id == id) else {
            return;
        };
        if before == Some(id) || self.databases.contains_key(&id) {
            return;
        }
        let mut profile = self.profiles.remove(at);
        profile.folder = folder;
        self.update_databases(&profile);
        if !self.is_temporary(id) {
            notices::report(self.store.connections().save(&profile), cx);
        }
        let at = before.and_then(|before| self.profiles.iter().position(|p| p.id == before));
        self.profiles
            .insert(at.unwrap_or(self.profiles.len()), profile);
        let order = self.profiles.iter().map(|profile| profile.id);
        let order = order.filter(|id| self.base(*id) == *id).collect();
        notices::report(self.store.connections().reorder(order), cx);
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Puts a folder into another one, before one of its folders or at the
    /// end. A folder can't go into itself.
    pub fn move_folder(
        &mut self,
        id: Uuid,
        parent: Option<Uuid>,
        before: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        if before == Some(id) || parent.is_some_and(|parent| self.is_inside(parent, id)) {
            return;
        }
        let Some(at) = self.folders.iter().position(|folder| folder.id == id) else {
            return;
        };
        let mut folder = self.folders.remove(at);
        folder.parent = parent;
        notices::report(self.store.connections().save_folder(&folder), cx);
        let at = before.and_then(|before| self.folders.iter().position(|f| f.id == before));
        self.folders
            .insert(at.unwrap_or(self.folders.len()), folder);
        let order = self.folders.iter().map(|folder| folder.id).collect();
        notices::report(self.store.connections().reorder_folders(order), cx);
        cx.emit(ConnectionsEvent::Changed);
    }

    /// Opens a connection with credentials the user just gave, for example in
    /// a URL. They are kept as the profile says once they turn out right.
    pub fn open_with(&mut self, id: Uuid, given: Credentials, cx: &mut Context<Self>) {
        drop(self.start(id, given, cx));
    }

    /// Opens a connection, unless it is open already. Everyone who asks gets
    /// the same one. Whoever only wants it open can ignore the receiver:
    /// failures are shown to the user anyway.
    pub fn open(&mut self, id: Uuid, cx: &mut Context<Self>) -> Receiver<Opened> {
        self.start(id, Credentials::default(), cx)
    }

    fn start(
        &mut self,
        id: Uuid,
        mut given: Credentials,
        cx: &mut Context<Self>,
    ) -> Receiver<Opened> {
        let (tx, rx) = bounded(1);
        let mut had = None;
        match self.status.get_mut(&id) {
            Some(Status::Open { connection, .. }) => {
                let _ = tx.try_send(Ok(connection.clone()));
                return rx;
            }
            Some(Status::Connecting { waiting, .. }) => {
                waiting.push(tx);
                return rx;
            }
            // Someone needs it now, and can answer questions.
            Some(Status::Reconnecting {
                credentials,
                params,
                ..
            }) => had = Some((credentials.clone(), params.clone())),
            Some(Status::Failed(_)) | None => {}
        }
        // Without a profile `tx` is dropped, and whoever waits hears that.
        let Some(profile) = self.profile(id).cloned() else {
            return rx;
        };
        if let Some((credentials, params)) = had {
            given = merge(given, credentials.moved(&params, &profile.params));
        }
        given = merge(given, self.credentials_of_server(id, &profile.params));
        let (remember, params) = (profile.remember, profile.params.clone());
        let known = self.with_vault(id, cx, move |vault, id| {
            vault.credentials(id, remember, &params)
        });
        let (core, prompts) = (self.core.clone(), self.prompts.clone());
        let work = cx.spawn(async move |this, cx| {
            let known = known.await;
            // Whoever has no keychain knows that already.
            if let Some(problem) = known.problem.filter(|p| *p != SecretError::Unavailable) {
                let title = "Saved passwords can't be read";
                let _ = this.update(cx, |_, cx| notices::error(title, problem.to_string(), cx));
            }
            let prompts = prompts.explaining(known.outdated);
            let given = merge(given, known.credentials);
            let pending = core.open_with(&profile, given, Some(prompts));
            let result = opened(pending).await;
            let _ = this.update(cx, |this, cx| this.finish(id, result, cx));
        });
        let connecting = Status::Connecting {
            waiting: vec![tx],
            _work: work,
            _busy: super::work::start(cx),
        };
        self.status.insert(id, connecting);
        cx.emit(ConnectionsEvent::Changed);
        rx
    }

    fn finish(&mut self, id: Uuid, result: Opened, cx: &mut Context<Self>) {
        let status = match &result {
            Ok(connection) => {
                self.keep_passwords(id, connection, cx);
                Status::Open {
                    connection: connection.clone(),
                    _watch: Self::watch(id, connection, cx),
                    _files: Self::watch_files(id, connection, cx),
                }
            }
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

    /// Now that they have proved to be right.
    fn keep_passwords(&mut self, id: Uuid, connection: &Connection, cx: &mut Context<Self>) {
        let Some(profile) = self.profile(id) else {
            return;
        };
        let params = profile.params.clone();
        // None if it was changed meanwhile to lead somewhere else, where the
        // user may have given another password already.
        let Some(credentials) = open_credentials(connection, &params) else {
            return;
        };
        // The keychain shows the name, and it is for the whole server.
        let name = self.profile(self.base(id)).unwrap_or(profile).name.clone();
        let remember = profile.remember;
        let kept = self.with_vault(id, cx, move |vault, id| {
            vault.keep(id, &name, remember, &params, &credentials)
        });
        self.report_vault(kept, cx);
    }

    /// Opens a connection only to see whether it works. The list doesn't
    /// change, and nothing is kept.
    pub fn test(
        &mut self,
        profile: ConnectionProfile,
        given: Credentials,
        cx: &mut Context<Self>,
    ) -> Task<Opened> {
        let id = profile.id;
        let open = self.connection(id);
        let open = open.and_then(|open| open_credentials(open, &profile.params));
        let known = match (open, self.profile(id).map(|saved| saved.remember)) {
            (Some(credentials), _) => Task::ready(Known {
                credentials,
                ..Known::default()
            }),
            (None, Some(before)) => {
                let params = profile.params.clone();
                self.with_vault(id, cx, move |vault, id| {
                    vault.credentials(id, before, &params)
                })
            }
            (None, None) => Task::ready(Known::default()),
        };
        let (core, prompts) = (self.core.clone(), self.prompts.clone());
        cx.spawn(async move |_, _| {
            let known = known.await;
            let prompts = prompts.explaining(known.outdated);
            let given = merge(given, known.credentials);
            opened(core.open_with(&profile, given, Some(prompts))).await
        })
    }

    /// Notices when the server hangs up, and tries to come back. Until then,
    /// it keeps what the user is asked for once the password has changed.
    fn watch(id: Uuid, connection: &Connection, cx: &mut Context<Self>) -> Task<()> {
        let metadata = connection.metadata().clone();
        let connection = connection.clone();
        cx.spawn(async move |this, cx| {
            let learned = connection.learned();
            let keep = async {
                while learned.recv().await.is_ok() {
                    let _ = this.update(cx, |this, cx| this.keep_passwords(id, &connection, cx));
                }
            };
            futures_lite::future::or(metadata.closed(), keep).await;
            let _ = this.update(cx, |this, cx| this.lost(id, &connection, cx));
        })
    }

    /// Notices what others do to a database that is a file.
    fn watch_files(id: Uuid, connection: &Connection, cx: &mut Context<Self>) -> Option<Task<()>> {
        let told = connection.watch()?;
        Some(cx.spawn(async move |this, cx| {
            while let Ok(outside) = told.recv().await {
                let _ = this.update(cx, |this, cx| match outside {
                    Outside::Changed { tables, by_others } => {
                        cx.emit(ConnectionsEvent::Outside {
                            id,
                            tables,
                            by_others,
                        });
                    }
                    Outside::Gone(path) => {
                        let text = format!(
                            "{path} was deleted, moved, or replaced by another file. What you \
                             change would be lost, so the connection was closed. Connect again \
                             to see what is there now."
                        );
                        this.close(id, cx);
                        // Not while this is being changed.
                        cx.defer(|cx| notices::error("The database file is gone", text, cx));
                    }
                });
            }
        }))
    }

    fn lost(&mut self, id: Uuid, connection: &Connection, cx: &mut Context<Self>) {
        // With the settings it has now, not those it was opened with.
        let Some(profile) = self.profile(id).cloned() else {
            return;
        };
        let params = profile.params.clone();
        let credentials = connection.credentials();
        let credentials = credentials.moved(&connection.profile().params, &params);
        let (core, with) = (self.core.clone(), credentials.clone());
        let work = cx.spawn(async move |this, cx| {
            let result = reconnect(&core, &profile, with, cx).await;
            finish_reconnecting(&this, id, result, cx);
        });
        let status = Status::Reconnecting {
            credentials,
            params: Box::new(params),
            _work: work,
        };
        self.status.insert(id, status);
        cx.emit(ConnectionsEvent::Closed { id, lost: true });
        cx.emit(ConnectionsEvent::Changed);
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

/// What opened a connection, if `params` lead to the same server.
fn open_credentials(connection: &Connection, params: &ConnectionParams) -> Option<Credentials> {
    let used = &connection.profile().params;
    (used.password_target() == params.password_target())
        .then(|| connection.credentials().moved(used, params))
}

/// What the user just typed goes before what was kept.
fn merge(given: Credentials, known: Credentials) -> Credentials {
    let mut ssh = known.ssh;
    ssh.extend(given.ssh);
    Credentials {
        password: given.password.or(known.password),
        key_passphrase: given.key_passphrase.or(known.key_passphrase),
        ssh,
    }
}

async fn opened(pending: Pending<Opened>) -> Opened {
    pending.recv().await.unwrap_or_else(|_| {
        Err(ConnectError::new(
            ConnectErrorKind::Server,
            "Connecting stopped unexpectedly.",
        ))
    })
}

/// Tries again and again, without asking the user anything, as nobody may be
/// there. Statements are never repeated: only the user knows how far they got.
async fn reconnect(
    core: &Core,
    profile: &ConnectionProfile,
    credentials: Credentials,
    cx: &mut AsyncApp,
) -> Opened {
    let mut result = Err(ConnectError::unreachable("The connection was lost."));
    for seconds in RECONNECT_AFTER {
        let pause = Duration::from_secs(seconds).max(Duration::from_millis(300));
        cx.background_executor().timer(pause).await;
        result = opened(core.open(profile, credentials.clone())).await;
        match &result {
            Err(error)
                if matches!(
                    error.kind,
                    // A server that is starting up says so.
                    ConnectErrorKind::Unreachable | ConnectErrorKind::Server
                ) => {}
            _ => break,
        }
    }
    result
}

fn finish_reconnecting(
    connections: &WeakEntity<Connections>,
    id: Uuid,
    result: Opened,
    cx: &mut AsyncApp,
) {
    // This runs inside the task that the status holds, which `finish` drops.
    // That is fine: nothing of it is left to do.
    let _ = connections.update(cx, |this, cx| this.finish(id, result, cx));
}
