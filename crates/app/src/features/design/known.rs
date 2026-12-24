//! Names that somebody may want to write in a form.

use gpui_kit::SharedString;
use otterbase_core::{catalog::*, ddl::DdlWriter};

fn schemas(catalog: &Catalog) -> impl Iterator<Item = &Schema> {
    let all = catalog.schemas.iter().map(AsRef::as_ref);
    all.filter(|schema: &&Schema| !schema.system)
}

/// The usual types, and those of the user.
pub fn types(ddl: &dyn DdlWriter, catalog: &Catalog) -> Vec<SharedString> {
    let own = schemas(catalog).flat_map(|schema| {
        let types = schema.types.iter();
        types.map(|t| ddl.name(&ObjectName::new(&*schema.name, &*t.name)).into())
    });
    let usual = ddl.type_names().iter().map(|name| (*name).into());
    usual.chain(own).collect()
}

pub fn tables(ddl: &dyn DdlWriter, catalog: &Catalog) -> Vec<SharedString> {
    let all = schemas(catalog).flat_map(|schema| {
        let tables = schema.relations.iter().filter(|table| {
            matches!(
                table.kind,
                RelationKind::Table | RelationKind::PartitionedTable
            )
        });
        tables.map(|t| ddl.name(&ObjectName::new(&*schema.name, &*t.name)).into())
    });
    all.collect()
}

pub fn roles(catalog: &Catalog) -> Vec<SharedString> {
    let server = catalog.server.iter();
    let roles = server.flat_map(|server| &server.roles);
    let roles = roles.filter(|role| !role.system);
    roles.map(|role| role.name.clone().into()).collect()
}

pub fn schema_names(catalog: &Catalog) -> Vec<SharedString> {
    let names = schemas(catalog).map(|schema| schema.name.clone().into());
    names.collect()
}
