use std::collections::{BTreeSet, HashMap};

use tokio_postgres::types::Type;

use super::{dialect::PostgresDialect, tap::RawColumn};
use crate::{
    ColumnInfo, ColumnSource, Dialect as _, QueryError, Session, TypeCategory, catalog::ObjectName,
};

/// What the server's description of a result says without asking further.
pub(super) fn describe(raw: RawColumn) -> ColumnInfo {
    let type_name = Type::from_oid(raw.type_id)
        .map(|ty| builtin_name(&ty, raw.type_modifier))
        .unwrap_or_default();
    ColumnInfo {
        category: PostgresDialect.type_category(&type_name),
        type_id: raw.type_id,
        type_name,
        source: (raw.table_id != 0 && raw.column_number != 0).then_some(ColumnSource {
            table_id: raw.table_id,
            column_number: raw.column_number,
            table: None,
            column: None,
        }),
        name: raw.name,
    }
}

/// `int4`, `numeric(10,2)`, `text[]`. The modifiers are packed the way each
/// type's own output function in Postgres unpacks them.
fn builtin_name(ty: &Type, modifier: i32) -> String {
    let (name, array) = match ty.name().strip_prefix('_') {
        Some(element) => (element, "[]"),
        None => (ty.name(), ""),
    };
    let details = match name {
        _ if modifier < 0 => String::new(),
        "varchar" | "bpchar" if modifier >= 4 => format!("({})", modifier - 4),
        "numeric" if modifier >= 4 => {
            let packed = modifier - 4;
            // The scale can be negative and has 11 bits.
            let scale = ((packed & 0x7ff) ^ 1024) - 1024;
            format!("({},{scale})", (packed >> 16) & 0xffff)
        }
        "time" | "timetz" | "timestamp" | "timestamptz" | "bit" | "varbit" => {
            format!("({modifier})")
        }
        _ => String::new(),
    };
    format!("{name}{details}{array}")
}

pub(super) async fn resolve(
    session: &Session,
    columns: &mut [ColumnInfo],
) -> Result<(), QueryError> {
    let types: BTreeSet<_> = columns
        .iter()
        .filter(|column| column.type_name.is_empty() && column.type_id != 0)
        .map(|column| column.type_id)
        .collect();
    if !types.is_empty() {
        let rows = session
            .fetch(&format!(
                "select oid, format_type(oid, null), typtype, typcategory \
                 from pg_catalog.pg_type where oid in ({})",
                list(types)
            ))
            .await?;
        let names: HashMap<u32, _> = rows
            .iter()
            .filter_map(|row| Some((row.parse(0)?, (row.text(1), row.text(2), row.text(3)))))
            .collect();
        for column in &mut *columns {
            if let Some((name, kind, category)) = names.get(&column.type_id) {
                column.type_name = (*name).to_owned();
                column.category = category_of(name, kind, category);
            }
        }
    }

    let sources: BTreeSet<_> = columns
        .iter()
        .filter_map(|column| column.source.as_ref())
        .map(|source| source.table_id)
        .collect();
    if sources.is_empty() {
        return Ok(());
    }
    let rows = session
        .fetch(&format!(
            "select c.oid, n.nspname, c.relname, a.attnum, a.attname \
             from pg_catalog.pg_class c \
             join pg_catalog.pg_namespace n on n.oid = c.relnamespace \
             join pg_catalog.pg_attribute a on a.attrelid = c.oid and not a.attisdropped \
             where c.oid in ({})",
            list(sources)
        ))
        .await?;
    let names: HashMap<(u32, i16), _> = rows
        .iter()
        .filter_map(|row| Some(((row.parse(0)?, row.parse(3)?), row)))
        .collect();
    for source in columns.iter_mut().filter_map(|c| c.source.as_mut()) {
        if let Some(row) = names.get(&(source.table_id, source.column_number)) {
            source.table = Some(ObjectName::new(row.text(1), row.text(2)));
            source.column = row.string(4);
        }
    }
    Ok(())
}

fn list(ids: BTreeSet<u32>) -> String {
    let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
    ids.join(",")
}

/// `kind` and `category` are `typtype` and `typcategory` in `pg_type`.
pub(super) fn category_of(name: &str, kind: &str, category: &str) -> TypeCategory {
    let known = PostgresDialect.type_category(name);
    match (kind, category) {
        _ if known != TypeCategory::Other => known,
        ("e", _) => TypeCategory::Enum,
        ("c", _) => TypeCategory::Composite,
        ("r" | "m", _) => TypeCategory::Range,
        // A domain has the category of what it is based on.
        (_, "A") => TypeCategory::Array,
        (_, "B") => TypeCategory::Boolean,
        (_, "D") => TypeCategory::DateTime,
        (_, "E") => TypeCategory::Enum,
        (_, "G") => TypeCategory::Geometry,
        (_, "I") => TypeCategory::Network,
        (_, "N") => TypeCategory::Number,
        (_, "S") => TypeCategory::Text,
        (_, "T") => TypeCategory::Interval,
        (_, "V") => TypeCategory::Binary,
        _ => TypeCategory::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_modifiers() {
        assert_eq!(builtin_name(&Type::INT4, -1), "int4");
        assert_eq!(builtin_name(&Type::TEXT_ARRAY, -1), "text[]");
        assert_eq!(builtin_name(&Type::VARCHAR, 24), "varchar(20)");
        let packed = ((10 << 16) | 2) + 4;
        assert_eq!(builtin_name(&Type::NUMERIC, packed), "numeric(10,2)");
        let negative = ((10 << 16) | (-3 & 0x7ff)) + 4;
        assert_eq!(builtin_name(&Type::NUMERIC, negative), "numeric(10,-3)");
        assert_eq!(builtin_name(&Type::TIMESTAMPTZ, 3), "timestamptz(3)");
    }
}
