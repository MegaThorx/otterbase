use gpui_kit::App;
use otterbase_core::{
    Dialect,
    catalog::{ObjectKind, ObjectRef},
    ddl::DdlWriter,
    driver,
};
use uuid::Uuid;

use crate::state::State;

/// The dialect of a connection, open or not.
pub fn dialect(connection: Uuid, cx: &App) -> Option<&'static dyn Dialect> {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.profile(connection)?;
    Some(driver::by_id(&profile.params.driver)?.dialect())
}

/// What writes SQL for the server of a connection. Until it is open, nobody
/// knows which server that is exactly.
pub fn ddl(connection: Uuid, cx: &App) -> Option<&'static dyn DdlWriter> {
    let connections = State::global(cx).connections.read(cx);
    match connections.connection(connection) {
        Some(open) => open.ddl(),
        None => dialect(connection, cx)?.ddl(),
    }
}

/// The name of an object as it has to be written in SQL, with its schema.
/// Parts of a table go by their own name.
pub fn sql_name(object: &ObjectRef, dialect: &dyn Dialect) -> String {
    let own = match object.kind {
        ObjectKind::Role => dialect.role(object.short_name()),
        _ => dialect.identifier(object.short_name()),
    };
    match object.kind.is_in_schema() && !object.kind.is_part() && !object.name.schema.is_empty() {
        true => format!("{}.{own}", dialect.identifier(&object.name.schema)),
        false => own,
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::catalog::{ObjectName, RelationKind};

    use super::*;

    #[test]
    fn names_for_sql() {
        let dialect = driver::by_id("postgres").unwrap().dialect();
        let table = ObjectName::new("shop", "Order");
        let name = |object| sql_name(&object, dialect);
        assert_eq!(
            name(ObjectRef::new(
                ObjectKind::Relation(RelationKind::Table),
                table.clone()
            )),
            "shop.\"Order\""
        );
        let column = ObjectRef::new(ObjectKind::Column, table).with_detail("id");
        assert_eq!(name(column), "id");
        assert_eq!(name(ObjectRef::schema("Shop")), "\"Shop\"");
        let role = ObjectRef::server(ObjectKind::Role, "me@%");
        assert_eq!(name(role.clone()), "\"me@%\"");
        let mysql = driver::by_id("mysql").unwrap().dialect();
        assert_eq!(sql_name(&role, mysql), "`me`@`%`");
    }
}
