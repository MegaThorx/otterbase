//! Relations that the database doesn't know: adding them, finding some by
//! name, and checking whether the rows fit. Those who use them ask
//! [`links`].

mod form;
mod tab;
#[cfg(test)]
mod tests;

use gpui_kit::{App, Window};
use otterbase_core::{
    Connection,
    catalog::{ObjectKind, ObjectName, RelationKind, VirtualKey},
};
use uuid::Uuid;

pub use form::ask;
pub use tab::VirtualKeys;

use crate::{
    registry::{Command, Menu, Place, Registry, Saved, TreeAction, TreeNode},
    shell,
    state::{State, links},
};

/// What is known already of a new key.
#[derive(Clone, Debug, Default)]
pub struct Start {
    pub table: ObjectName,
    pub column: Option<String>,
    pub references: Option<ObjectName>,
    pub referenced_column: Option<String>,
}

pub fn register(registry: &mut Registry) {
    registry.document::<VirtualKeys>();
    registry.tree_action(
        TreeAction::new(
            "New virtual key",
            "1 virtual",
            |node, _| start_of(node).is_some(),
            |node, window, cx| {
                if let Some((connection, start)) = start_of(node) {
                    ask(connection, start, window, cx);
                }
            },
        )
        .rare(),
    );
    registry.command(
        Command::new("keys.virtual", "Virtual keys", |window, cx| {
            if let Some(id) = State::global(cx).connections.read(cx).active() {
                show(id, window, cx);
            }
        })
        .menu(Menu::View, "3 diagram")
        .place(Place::new("With a connection", |cx| {
            State::global(cx).connections.read(cx).active().is_some()
        })),
    );
}

fn start_of(node: &TreeNode) -> Option<(Uuid, Start)> {
    let TreeNode::Object { connection, object } = node else {
        return None;
    };
    let column = match object.kind {
        ObjectKind::Column => Some(object.short_name().to_owned()),
        ObjectKind::Relation(
            RelationKind::Table | RelationKind::PartitionedTable | RelationKind::ForeignTable,
        ) => None,
        _ => return None,
    };
    let start = Start {
        table: object.name.clone(),
        column,
        ..Start::default()
    };
    Some((*connection, start))
}

/// The tab with all virtual keys of a database.
pub fn show(connection: Uuid, window: &mut Window, cx: &mut App) {
    let known = shell::find::<VirtualKeys>(cx, |tab| tab.connection == Some(connection));
    match known {
        Some(tab) => shell::show(&tab, window, cx),
        None => {
            let saved = Saved {
                connection: Some(connection),
                ..Saved::default()
            };
            drop(shell::open::<VirtualKeys>(saved, window, cx));
        }
    }
}

pub fn add(connection: Uuid, keys: Vec<VirtualKey>, cx: &mut App) {
    if let Some(place) = links::place(connection, cx) {
        let links = State::global(cx).links.clone();
        links.update(cx, |links, cx| links.add(&place, keys, cx));
    }
}

pub fn remove(connection: Uuid, key: &VirtualKey, cx: &mut App) {
    if let Some(place) = links::place(connection, cx) {
        let links = State::global(cx).links.clone();
        links.update(cx, |links, cx| links.remove(&place, key, cx));
    }
}

/// `orders (customer_id)`, with the schema if there could be a doubt.
fn side(table: &ObjectName, columns: &[String]) -> String {
    format!("{table} ({})", columns.join(", "))
}

/// How many rows refer to one that isn't there. Dropping the work stops the
/// statement.
async fn count_orphans(connection: Connection, key: VirtualKey) -> Result<u64, String> {
    let sql = key.check_sql(connection.dialect());
    let session = connection.open_session().recv().await;
    let session = session.map_err(|_| "The connection was closed.".to_owned())?;
    let session = session.map_err(|error| error.message)?;
    let rows = session.fetch(&sql).await.map_err(|error| error.message)?;
    let count = rows.iter().next().and_then(|row| row.text(0).parse().ok());
    count.ok_or_else(|| "The database gave no number.".to_owned())
}

/// What a check found, in words.
fn result(found: &Result<u64, String>) -> String {
    match found {
        Ok(0) => "All rows fit".to_owned(),
        Ok(count) => {
            let rows = crate::ui::count(*count as usize, "row refers", "rows refer");
            format!("{rows} to nothing")
        }
        Err(message) => message.clone(),
    }
}
