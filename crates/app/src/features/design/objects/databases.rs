//! Dialogs for new schemas and databases, and for extensions.

use std::sync::Arc;

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::*,
    ddl::{Action, Features},
};
use uuid::Uuid;

use super::Place;
use crate::features::design::{dialog::ask, form::Field, known};

struct Named {
    has: Features,
    known: Arc<Catalog>,
    name: String,
    owner: String,
    template: String,
    encoding: String,
}

impl Named {
    fn new(place: &Place) -> Self {
        Self {
            has: place.has,
            known: place.known.clone(),
            name: String::new(),
            owner: String::new(),
            template: String::new(),
            encoding: String::new(),
        }
    }
}

fn named_fields(model: &Named) -> Vec<Field<Named>> {
    let collations = model.has.collations;
    let mut fields = vec![
        Field::text(
            "name",
            "Name",
            |model: &Named| model.name.clone(),
            |model, text| model.name = text,
        ),
        Field::text(
            "owner",
            "Owner",
            |model: &Named| model.owner.clone(),
            |model, text| model.owner = text,
        )
        .placeholder("You")
        .suggest(|model| known::roles(&model.known)),
    ];
    if !model.has.databases {
        fields[1] = Field::text(
            "collation",
            "Collation",
            |model: &Named| model.encoding.clone(),
            |model, text| model.encoding = text,
        )
        .placeholder("As in the server")
        .suggest(move |_| collations.iter().map(|name| (*name).into()).collect());
    }
    fields
}

pub fn new_schema(connection: Uuid, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let here = place.clone();
    let make = move |model: &Named| match model.name.is_empty() {
        true => Err("The schema needs a name.".into()),
        false if !here.has.databases => here.act(&Action::CreateDatabase {
            name: &model.name,
            owner: "",
            template: "",
            encoding: &model.encoding,
        }),
        false => here.act(&Action::CreateSchema {
            name: &model.name,
            owner: &model.owner,
        }),
    };
    let model = Named::new(&place);
    ask(
        place.ask("New schema", "Create", model, named_fields, make),
        window,
        cx,
    );
}

pub fn new_database(connection: Uuid, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let here = place.clone();
    let fields = |model: &Named| {
        let mut fields = named_fields(model);
        fields.push(
            Field::text(
                "template",
                "Copy of",
                |model: &Named| model.template.clone(),
                |model, text| model.template = text,
            )
            .placeholder("template1")
            .suggest(|model| {
                let server = model.known.server.iter();
                let databases = server.flat_map(|server| &server.databases);
                let databases = databases.map(|database| database.name.clone().into());
                databases.chain(["template0".into()]).collect()
            }),
        );
        fields.push(
            Field::text(
                "encoding",
                "Encoding",
                |model: &Named| model.encoding.clone(),
                |model, text| model.encoding = text,
            )
            .placeholder("As in the template")
            .suggest(|_| ["UTF8", "LATIN1", "SQL_ASCII"].map(Into::into).to_vec()),
        );
        fields
    };
    let make = move |model: &Named| match model.name.is_empty() {
        true => Err("The database needs a name.".into()),
        false => here.act(&Action::CreateDatabase {
            name: &model.name,
            owner: &model.owner,
            template: &model.template,
            encoding: &model.encoding,
        }),
    };
    let model = Named::new(&place);
    ask(
        place.ask("New database", "Create", model, fields, make),
        window,
        cx,
    );
}

struct Install {
    known: Arc<Catalog>,
    name: String,
    schema: String,
    version: String,
    cascade: bool,
}

pub fn install_extension(connection: Uuid, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let fields = |model: &Install| {
        let server = model.known.server.as_ref();
        let mut available = server
            .iter()
            .flat_map(|server| &server.available_extensions);
        let found = available.find(|extension| extension.name == model.name);
        let mut fields = vec![
            Field::text(
                "name",
                "Name",
                |model: &Install| model.name.clone(),
                |model, text| model.name = text,
            )
            .suggest(|model| {
                let server = model.known.server.iter();
                let available = server.flat_map(|server| &server.available_extensions);
                available
                    .map(|extension| extension.name.clone().into())
                    .collect()
            }),
        ];
        if let Some(extension) = found {
            let comment = extension.comment.clone().unwrap_or_default();
            fields.push(Field::note(
                "about",
                format!("{comment} ({})", extension.version),
            ));
        }
        fields.extend([
            Field::text(
                "schema",
                "Schema",
                |model: &Install| model.schema.clone(),
                |model, text| model.schema = text,
            )
            .placeholder("The first in the search path")
            .suggest(|model| known::schema_names(&model.known)),
            Field::text(
                "version",
                "Version",
                |model: &Install| model.version.clone(),
                |model, text| model.version = text,
            )
            .placeholder("The newest"),
            Field::flag(
                "cascade",
                "Also install the extensions it needs",
                |model: &Install| model.cascade,
                |model, on| model.cascade = on,
            ),
        ]);
        fields
    };
    let here = place.clone();
    let make = move |model: &Install| match model.name.trim().is_empty() {
        true => Err("Choose an extension.".into()),
        false => here.act(&Action::InstallExtension {
            name: model.name.trim(),
            schema: &model.schema,
            version: &model.version,
            cascade: model.cascade,
        }),
    };
    let model = Install {
        known: place.known.clone(),
        name: String::new(),
        schema: String::new(),
        version: String::new(),
        cascade: false,
    };
    ask(
        place.ask("Install an extension", "Install", model, fields, make),
        window,
        cx,
    );
}

pub fn update_extension(connection: Uuid, name: &str, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let server = place.known.server.clone().unwrap_or_default();
    let installed = server.extensions.iter().find(|e| e.name == name);
    let version = installed.map(|e| e.version.clone()).unwrap_or_default();
    let fields = |_: &String| {
        vec![
            Field::text(
                "version",
                "To version",
                |version: &String| version.clone(),
                |version, text| *version = text,
            )
            .placeholder("The newest"),
        ]
    };
    let (here, own) = (place.clone(), name.to_owned());
    let make = move |version: &String| {
        here.act(&Action::UpdateExtension {
            name: &own,
            version,
        })
    };
    let title = format!("Update {name}, now at {version}");
    ask(
        place.ask(title, "Update", String::new(), fields, make),
        window,
        cx,
    );
}
