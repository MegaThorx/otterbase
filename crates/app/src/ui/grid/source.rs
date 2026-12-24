//! Where the rows of a grid come from, and what can be done with them there.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui_kit::{App, SharedString};
use otterbase_core::{
    ColumnInfo, Connection, ConnectionParams, Dialect, Session, TransactionState,
    catalog::{Column, Generated, ObjectName},
    data::{EditTarget, Locator, TableDetails, reads_table_once},
};

use uuid::Uuid;

use super::delegate::ColumnNote;
use crate::state::links;

/// The table behind a grid.
#[derive(Clone)]
pub struct Source {
    pub dialect: &'static dyn Dialect,
    pub details: Arc<TableDetails>,
    /// For each column of the grid the column of the table, unless it was
    /// computed.
    pub columns: Vec<Option<String>>,
    /// What reads a row again, one expression for each column of the data.
    pub expressions: Vec<String>,
    /// How rows are changed, or why they can't be.
    pub target: Result<EditTarget, SharedString>,
    /// How a row is found again just to read it.
    pub finder: Option<EditTarget>,
    /// Where the columns of [`Dialect::row_address`] start in the data.
    pub address: Option<usize>,
    /// See [`save`](otterbase_core::data::save).
    pub settings: Option<Vec<String>>,
    pub worker: Worker,
}

/// The session that saves and looks things up.
#[derive(Clone)]
pub enum Worker {
    /// The one the rows came from, with its transaction and its settings.
    Same(Rc<TabSession>),
    /// One of its own, opened when it is first needed.
    Own(Rc<OwnWorker>),
}

/// The session of a query tab. All results of the tab share this, so that none
/// of them keeps the session, and with it a transaction, once the tab has let
/// go of it. After a reconnect it gets another one.
pub struct TabSession {
    connection: Uuid,
    params: ConnectionParams,
    session: RefCell<Option<Session>>,
    /// How the session writes values, as far as that is known.
    settings: RefCell<Option<Vec<String>>>,
    /// For committing by hand: what starts a transaction.
    begin: RefCell<Option<String>>,
}

impl TabSession {
    pub fn new(connection: &Connection) -> Self {
        let profile = connection.profile();
        Self {
            connection: profile.id,
            params: profile.params.clone(),
            session: RefCell::new(None),
            settings: RefCell::new(None),
            begin: RefCell::new(None),
        }
    }

    /// Whether rows from here can be saved there.
    pub fn is_for(&self, connection: &Connection) -> bool {
        is_same(self.connection, &self.params, connection)
    }

    pub fn renew(&self, session: Session, settings: Option<Vec<String>>) {
        self.session.replace(Some(session));
        self.settings.replace(settings);
    }

    pub fn connection(&self) -> Uuid {
        self.connection
    }

    pub fn get(&self) -> Option<Session> {
        let session = self.session.borrow().clone();
        session.filter(|session| !session.is_closed())
    }

    pub fn let_go(&self) {
        self.session.replace(None);
    }

    pub fn settings(&self) -> Option<Vec<String>> {
        self.settings.borrow().clone()
    }

    pub fn set_settings(&self, settings: Option<Vec<String>>) {
        self.settings.replace(settings);
    }

    pub fn set_begin(&self, begin: Option<String>) {
        self.begin.replace(begin);
    }
}

/// A saved connection can be changed to lead to another server, where the same
/// table has other rows.
fn is_same(id: Uuid, params: &ConnectionParams, connection: &Connection) -> bool {
    let profile = connection.profile();
    profile.id == id && profile.params == *params
}

pub struct OwnWorker {
    connection: RefCell<Connection>,
    session: RefCell<Option<Session>>,
}

impl Worker {
    pub fn own(connection: Connection) -> Self {
        Self::Own(Rc::new(OwnWorker {
            connection: RefCell::new(connection),
            session: RefCell::new(None),
        }))
    }

    /// The saved connection behind it.
    pub fn connection(&self) -> Uuid {
        match self {
            Self::Same(tab) => tab.connection(),
            Self::Own(own) => own.connection.borrow().profile().id,
        }
    }

    /// Goes on with a connection that was opened again.
    pub fn reconnected(&self, connection: &Connection) {
        if let Self::Own(own) = self {
            let profile = own.connection.borrow().profile().clone();
            if is_same(profile.id, &profile.params, connection) {
                own.connection.replace(connection.clone());
            }
        }
    }

    pub async fn session(&self) -> Result<Session, String> {
        let own = match self {
            Self::Same(tab) => {
                return tab.get().ok_or_else(|| {
                    "The session of these rows is closed. Connect again, or run a \
                     query on the same connection, then save."
                        .into()
                });
            }
            Self::Own(own) => own,
        };
        let open = own.session.borrow().clone();
        if let Some(session) = open.filter(|session| !session.is_closed()) {
            return Ok(session);
        }
        let opening = own.connection.borrow().open_session();
        match opening.recv().await {
            Ok(Ok(session)) => {
                own.session.replace(Some(session.clone()));
                Ok(session)
            }
            Ok(Err(error)) => Err(error.message),
            Err(_) => Err("The connection was closed.".into()),
        }
    }

    /// Whether what it saves waits for a commit by the user.
    pub fn is_in_transaction(&self) -> bool {
        match self {
            Self::Same(tab) => tab
                .get()
                .is_some_and(|session| session.transaction() != TransactionState::None),
            Self::Own(_) => false,
        }
    }

    /// See [`save`](otterbase_core::data::save).
    pub fn begin(&self) -> Option<String> {
        match self {
            Self::Same(tab) => tab.begin.borrow().clone(),
            Self::Own(_) => None,
        }
    }
}

const READ_ONLY: &str = "This connection is read-only.";

/// Longer queries aren't searched for their table.
const MAX_SQL: usize = 100_000;

impl Source {
    /// The table behind the result of a query. The error says why there is
    /// none, or none whose rows could be told apart.
    pub async fn of_query(
        connection: &Connection,
        tab: &Rc<TabSession>,
        columns: Vec<ColumnInfo>,
        sql: &str,
    ) -> Result<(Self, Vec<ColumnInfo>), (SharedString, Vec<ColumnInfo>)> {
        let unresolved = columns.clone();
        let columns = match connection.resolve_columns(columns).recv().await {
            Ok(Ok(columns)) => columns,
            Ok(Err(error)) => return Err((error.message.into(), unresolved)),
            Err(_) => return Err(("The connection was closed.".into(), unresolved)),
        };
        let fail = |why: &str| (SharedString::from(why.to_owned()), columns.clone());
        if sql.len() > MAX_SQL {
            return Err(fail(
                "Rows can't be changed because the query is very long.",
            ));
        }
        let mut tables = columns
            .iter()
            .filter_map(|column| column.source.as_ref()?.table.as_ref());
        let Some(table) = tables.next().cloned() else {
            return Err(fail("These values were computed and belong to no table."));
        };
        if tables.any(|other| *other != table) {
            return Err(fail(
                "Rows can't be changed because they come from more than one table.",
            ));
        }
        let dialect = connection.dialect();
        if !reads_table_once(sql, &table.name, dialect) {
            return Err(fail(
                "Rows can't be changed because the query may read the table more than once.",
            ));
        }
        let names: Vec<_> = columns
            .iter()
            .map(|column| column.source.as_ref()?.column.clone())
            .collect();
        let details = match connection.describe_table(&table).recv().await {
            Ok(Ok(Some(details))) => details,
            Ok(Ok(None)) => return Err(fail("The table doesn't exist any more.")),
            Ok(Err(error)) => return Err(fail(&error.message)),
            Err(_) => return Err(fail("The connection was closed.")),
        };
        let expressions = names
            .iter()
            .map(|name| match name {
                Some(name) => dialect.quote_identifier(name),
                None => "null".into(),
            })
            .collect();
        let worker = Worker::Same(tab.clone());
        let mut source = Self::new(dialect, details, names, expressions, None, worker);
        if tab.get().is_some_and(|session| session.is_read_only()) {
            source.target = Err(READ_ONLY.into());
        }
        Ok((source, columns))
    }

    pub fn new(
        dialect: &'static dyn Dialect,
        details: TableDetails,
        columns: Vec<Option<String>>,
        expressions: Vec<String>,
        address_at: Option<usize>,
        worker: Worker,
    ) -> Self {
        let shown: Vec<&str> = columns.iter().flatten().map(String::as_str).collect();
        let has_twice = (1..shown.len()).any(|ix| shown[..ix].contains(&shown[ix]));
        let target = match has_twice {
            true => Err("Rows can't be changed because a column is shown twice.".into()),
            false => EditTarget::find(&details, &shown, address_at.is_some(), dialect)
                .map_err(SharedString::from),
        };
        let finder = target.clone().ok().or_else(|| {
            let mut keys = details.keys.iter();
            let key = keys.find(|key| key.iter().all(|name| shown.contains(&name.as_str())));
            let address = || Locator::Address(details.row_address(dialect));
            let locator = match key {
                Some(key) => Some(Locator::Key(key.clone())),
                None => address_at.map(|_| address()),
            };
            Some(EditTarget::new(&details, locator.filter(|_| !has_twice)?))
        });
        Self {
            dialect,
            details: Arc::new(details),
            columns,
            expressions,
            target,
            finder,
            address: address_at,
            settings: None,
            worker,
        }
    }

    pub fn refuse(&mut self) {
        self.lock(READ_ONLY);
    }

    /// Rows can still be found and read, but not changed.
    pub fn lock(&mut self, why: &'static str) {
        self.target = Err(why.into());
    }

    /// The table with virtual keys among the real ones, to follow both.
    pub fn relations(&self, cx: &App) -> Arc<TableDetails> {
        let keys = links::keys(self.worker.connection(), cx);
        if keys.is_empty() {
            return self.details.clone();
        }
        let mut details = (*self.details).clone();
        details.add_virtual_keys(&keys);
        Arc::new(details)
    }

    pub fn table(&self) -> &ObjectName {
        &self.details.name
    }

    pub fn column(&self, column: usize) -> Option<&Column> {
        let name = self.columns.get(column)?.as_ref()?;
        self.details.relation.column(name)
    }

    /// The name of a column in the table, for SQL.
    pub fn quoted(&self, column: usize) -> String {
        let name = self.columns[column].as_deref().unwrap_or_default();
        self.dialect.quote_identifier(name)
    }

    /// Which column of the grid shows this one of the table.
    pub fn place(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|column| column.as_deref() == Some(name))
    }

    pub fn labels(&self, column: usize) -> Option<&Vec<String>> {
        self.details.labels.get(self.columns.get(column)?.as_ref()?)
    }

    /// Why values of this column can't be changed. Rows as a whole may be
    /// fixed as well; see `target`.
    pub fn locked(&self, column: usize, is_new: bool) -> Option<SharedString> {
        let Some(known) = self.column(column) else {
            return Some("This column was computed by the query.".into());
        };
        match known.generated {
            Generated::Stored(_) | Generated::Virtual(_) => {
                return Some("The database computes this column.".into());
            }
            Generated::IdentityAlways => {
                return Some("The database numbers this column by itself.".into());
            }
            Generated::No | Generated::IdentityByDefault => {}
        }
        if !is_new && !self.details.may_update.contains(&known.name) {
            return Some("You don't have permission to change this column.".into());
        }
        None
    }

    /// What the header says about each column.
    pub fn notes(&self) -> Vec<ColumnNote> {
        let relation = &self.details.relation;
        let key = self.details.keys.first();
        let notes = self.columns.iter().enumerate().map(|(ix, name)| {
            let mut note = ColumnNote::default();
            let (Some(name), Some(column)) = (name, self.column(ix)) else {
                note.locked = self.locked(ix, false);
                return note;
            };
            note.is_key = key.is_some_and(|key| key.contains(name));
            let mut references = relation
                .foreign_keys
                .iter()
                .filter(|key| key.columns.contains(name));
            if let Some(reference) = references.next() {
                note.is_reference = true;
                let table = &reference.references.name;
                note.details.push(format!("Refers to {table}").into());
            }
            if !column.nullable {
                note.details.push("Never NULL".into());
            }
            match &column.generated {
                Generated::No => note.details.extend(
                    column
                        .default
                        .iter()
                        .map(|text| format!("Default {text}").into()),
                ),
                Generated::IdentityAlways | Generated::IdentityByDefault => {
                    note.details.push("Default is the next number".into());
                }
                Generated::Stored(sql) | Generated::Virtual(sql) => {
                    note.details.push(format!("Computed as {sql}").into());
                }
            }
            note.details
                .extend(column.comment.clone().map(SharedString::from));
            note.locked = self.locked(ix, false);
            note
        });
        notes.collect()
    }

    /// The columns of the data that find a row again: each with its name.
    pub fn locator(&self) -> Vec<(String, usize)> {
        let Some(finder) = &self.finder else {
            return Vec::new();
        };
        match &finder.locator {
            Locator::Key(names) => names
                .iter()
                .filter_map(|name| Some((name.clone(), self.place(name)?)))
                .collect(),
            Locator::Address(names) => {
                let first = self.address.unwrap_or_default();
                names.iter().cloned().zip(first..).collect()
            }
        }
    }

    pub fn is_by_address(&self) -> bool {
        matches!(&self.target, Ok(target) if matches!(target.locator, Locator::Address(_)))
    }
}
