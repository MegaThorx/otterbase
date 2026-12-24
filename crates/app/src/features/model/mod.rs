//! Models: tables that are planned in a diagram and kept in a file, apart from
//! any database. [`compare`] puts them next to one.

mod compare;
mod document;
mod files;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use gpui_kit::{App, AppContext as _, AsyncApp, Context, Entity, SharedString, Window};
use otterbase_core::{
    catalog::{Catalog, Introspect, ObjectKind, ObjectName, RelationKind, Schemas},
    ddl::DdlWriter,
    driver::{self, Driver},
    model::Model,
};
use uuid::Uuid;

use crate::{
    registry::{Command, Menu, Place, Registry, TreeAction, TreeNode},
    shell,
    state::{State, notices},
    ui,
};
pub use document::ModelDocument;

/// The key context of a model, around everything it shows.
const CONTEXT: &str = "Model";

pub fn register(registry: &mut Registry) {
    registry.document::<ModelDocument>();
    registry.tree_action(
        TreeAction::new(
            "New model of its tables",
            "2 view",
            |node, cx| chosen(node).is_some_and(|(id, _)| can_model(id, cx)),
            |node, window, cx| {
                if let Some((connection, what)) = chosen(node) {
                    of_database(connection, what, window, cx);
                }
            },
        )
        .rare(),
    );
    registry.command(Command::new("model.new", "New model", new).menu(Menu::File, "2 model"));
    registry.command(
        Command::new("model.open", "Open a model", files::choose).menu(Menu::File, "2 model"),
    );
    let mut add = |id, title, shortcut: &'static str, run: fn(&mut Window, &mut App)| {
        let command = Command::new(id, title, run).place(Place::new("In a model", |cx| {
            shell::active::<ModelDocument>(cx).is_some()
        }));
        registry.command(match shortcut {
            "" => command,
            _ => command.shortcut(shortcut).context(CONTEXT),
        });
    };
    add(
        "model.save",
        "Save the model",
        "secondary-s",
        |window, cx| {
            with(window, cx, ModelDocument::save_file);
        },
    );
    add(
        "model.save_as",
        "Save the model as",
        "secondary-shift-s",
        |window, cx| with(window, cx, ModelDocument::save_file_as),
    );
    add(
        "model.undo",
        "Undo in the model",
        "secondary-z",
        |window, cx| {
            with(window, cx, |model, window, cx| model.step(true, window, cx));
        },
    );
    add(
        "model.redo",
        "Redo in the model",
        "secondary-shift-z",
        |window, cx| {
            with(window, cx, |model, window, cx| {
                model.step(false, window, cx)
            });
        },
    );
    add(
        "model.table",
        "Add a table to the model",
        "",
        |window, cx| {
            with(window, cx, ModelDocument::add_table);
        },
    );
    add("model.script", "Script of the model", "", |window, cx| {
        with(window, cx, ModelDocument::open_script);
    });
}

fn with(
    window: &mut Window,
    cx: &mut App,
    act: impl FnOnce(&mut ModelDocument, &mut Window, &mut Context<ModelDocument>),
) {
    if let Some(model) = shell::active::<ModelDocument>(cx) {
        model.update(cx, |model, cx| act(model, window, cx));
    }
}

/// Those whose tables can be planned.
fn drivers() -> impl Iterator<Item = &'static dyn Driver> {
    let can = |ddl: &'static dyn DdlWriter| ddl.can_alter();
    let all = driver::ALL.iter().copied();
    all.filter(move |driver| driver.dialect().ddl().is_some_and(can))
}

fn driver_of(connection: Uuid, cx: &App) -> Option<String> {
    let connections = State::global(cx).connections.read(cx);
    Some(connections.profile(connection)?.params.driver.clone())
}

/// Whether tables like those of this connection can be planned.
pub fn can_model(connection: Uuid, cx: &App) -> bool {
    let id = driver_of(connection, cx);
    drivers().any(|driver| Some(driver.id()) == id.as_deref())
}

/// An empty one.
fn new(window: &mut Window, cx: &mut App) {
    let active = State::global(cx).connections.read(cx).active();
    let active = active.filter(|id| can_model(*id, cx));
    let own = active.and_then(|id| driver_of(id, cx));
    let usual = drivers().next().map(|driver| driver.id().to_owned());
    let Some(driver) = own.or(usual) else {
        return;
    };
    let done = move |name: String, window: &mut Window, cx: &mut App| {
        // The usual schema of Postgres, and a database that likely isn't there
        // yet for others.
        let schema = match driver.as_str() {
            "postgres" => "public",
            "sqlite" => "main",
            _ => "app",
        };
        open(Model::new(&driver, schema), Some(name), window, cx);
    };
    ui::ask_text("Name of the new model", "", "Create", done, window, cx);
}

fn open(
    model: Model,
    name: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ModelDocument> {
    shell::open(document::saved(&model, name, None), window, cx)
}

/// Which tables of a database.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Schema(String),
    Tables(BTreeSet<ObjectName>),
}

fn chosen(node: &TreeNode) -> Option<(Uuid, What)> {
    let TreeNode::Object { connection, object } = node else {
        return None;
    };
    let what = match object.kind {
        ObjectKind::Schema => What::Schema(object.name.schema.clone()),
        _ => return None,
    };
    Some((*connection, what))
}

/// Reads these tables with everything that belongs to them.
async fn read(
    connection: Uuid,
    what: What,
    cx: &mut AsyncApp,
) -> Result<(Catalog, BTreeSet<ObjectName>), SharedString> {
    let connections = cx.update(|cx| State::global(cx).connections.clone());
    let opened = connections.update(cx, |connections, cx| connections.open(connection, cx));
    let open = match opened.recv().await {
        Ok(Ok(open)) => open,
        Ok(Err(error)) => return Err(error.message.into()),
        Err(_) => return Err("Connecting was stopped.".into()),
    };
    let mut names: Vec<String> = match &what {
        What::Schema(name) => vec![name.clone()],
        What::Tables(tables) => tables.iter().map(|table| table.schema.clone()).collect(),
    };
    names.dedup();
    let wanted = Introspect {
        schemas: Schemas::Named(names.clone()),
        definitions: true,
        ..Introspect::default()
    };
    let mut catalog = match open.introspect(wanted).recv().await {
        Ok(Ok(catalog)) => catalog,
        Ok(Err(error)) => return Err(error.message.into()),
        Err(_) => return Err("The connection was closed.".into()),
    };
    // Tables can have types of any other schema.
    let known = cx.update(|cx| State::global(cx).catalogs.read(cx).catalog(connection));
    for schema in known.iter().flat_map(|known| &known.schemas) {
        if !schema.system && schema.loaded && !names.contains(&schema.name) {
            catalog.schemas.retain(|other| other.name != schema.name);
            catalog.schemas.push(schema.clone());
        }
    }
    catalog.schemas.sort_by(|a, b| a.name.cmp(&b.name));
    let tables = match what {
        What::Tables(tables) => tables,
        What::Schema(name) => {
            let schema = catalog.schema(&name);
            let relations = schema.into_iter().flat_map(|schema| &schema.relations);
            let own = relations.filter(|table| {
                table.extension.is_none()
                    && matches!(
                        table.kind,
                        RelationKind::Table | RelationKind::PartitionedTable
                    )
            });
            own.map(|table| ObjectName::new(name.clone(), table.name.clone()))
                .collect()
        }
    };
    Ok((catalog, tables))
}

/// A new model with these tables.
pub fn of_database(connection: Uuid, what: What, window: &mut Window, cx: &mut App) {
    let Some(driver) = driver_of(connection, cx) else {
        return;
    };
    window
        .spawn(cx, async move |cx| {
            let found = read(connection, what.clone(), cx).await;
            let made = match found {
                Err(error) => Err(error),
                Ok((catalog, tables)) => {
                    let make = async move { Model::of(&driver, &catalog, &tables) };
                    Ok(cx.background_spawn(make).await)
                }
            };
            let _ = cx.update(|window, cx| match made {
                Ok(model) => {
                    let name = match &what {
                        What::Schema(name) => Some(name.clone()),
                        What::Tables(_) => None,
                    };
                    let saved = document::saved(&model, name, Some(connection));
                    let _: Entity<ModelDocument> = shell::open(saved, window, cx);
                }
                Err(error) => notices::error("The tables can't be read", error, cx),
            });
        })
        .detach();
}
