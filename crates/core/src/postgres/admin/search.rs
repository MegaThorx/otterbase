use super::{identifier, json_list, literal, qualified};
use crate::{
    Dialect as _, QueryError, Session, TypeCategory,
    admin::{MatchKind, SearchColumn, SearchTable, SearchType, TableSearch, ValueSearch},
    catalog::ObjectName,
    postgres::PostgresDialect,
};

/// Characters shown of a match.
const SHOWN: usize = 300;

/// Partitions are searched one by one, so the tables they form are left out.
fn tables_query(schemas: &[String]) -> String {
    let names: Vec<_> = schemas.iter().map(|schema| literal(schema)).collect();
    let place = match names.is_empty() {
        true => "!~ '^pg_' and n.nspname <> 'information_schema'".to_owned(),
        false => format!("in ({})", names.join(", ")),
    };
    format!(
        "select n.nspname, c.relname, case when c.reltuples >= 0 then c.reltuples end,
    c.relpages::float * current_setting('block_size')::float,
    (select json_agg(json_build_array(a.attname, format_type(b.oid, null),
            t.typtype) order by a.attnum) filter (where a.may_read)
     from (select *, has_column_privilege(attrelid, attnum, 'select') as may_read
        from pg_attribute where attrelid = c.oid and attnum > 0 and not attisdropped) a
     join pg_type t on t.oid = a.atttypid
     join pg_type b on b.oid = case when t.typtype = 'd' then t.typbasetype else t.oid end),
    (select json_agg(a.attname order by k.place) from pg_index i
     cross join unnest(i.indkey) with ordinality k (number, place)
     join pg_attribute a on a.attrelid = c.oid and a.attnum = k.number
     where i.indrelid = c.oid and i.indisprimary and k.place <= i.indnkeyatts),
    (select bool_and(has_column_privilege(attrelid, attnum, 'select')) from pg_attribute
     where attrelid = c.oid and attnum > 0 and not attisdropped)
from pg_class c join pg_namespace n on n.oid = c.relnamespace
where c.relkind in ('r', 'm') and n.nspname {place}
    and has_schema_privilege(n.oid, 'usage')
order by c.relpages, 1, 2"
    )
}

pub async fn tables(session: &Session, schemas: &[String]) -> Result<Vec<SearchTable>, QueryError> {
    let rows = session.fetch(&tables_query(schemas)).await?;
    let tables = rows.iter().map(|row| {
        let columns: Vec<(String, String, String)> = row
            .get(4)
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        let columns: Vec<_> = columns
            .into_iter()
            .map(|(name, type_name, kind)| SearchColumn {
                category: match kind.as_str() {
                    "e" => TypeCategory::Enum,
                    "c" => TypeCategory::Composite,
                    _ => PostgresDialect.type_category(&type_name),
                },
                name,
                type_name,
            })
            .collect();
        let key = json_list(row.get(5));
        // One that can't be read can't be shown either.
        let has_key = key
            .iter()
            .all(|name| columns.iter().any(|column| column.name == *name));
        SearchTable {
            name: ObjectName::new(row.text(0), row.text(1)),
            rows: row.parse(2),
            bytes: row.parse(3),
            columns,
            key: if has_key { key } else { Vec::new() },
            is_restricted: !row.bool(6),
        }
    });
    Ok(tables.collect())
}

/// One process, a time limit, and no waiting for locks: the others on the
/// server come first.
pub fn settings(search: &ValueSearch) -> Vec<String> {
    vec![
        "set session characteristics as transaction read only".to_owned(),
        format!(
            "set statement_timeout = {}",
            search.time_per_table.as_millis()
        ),
        "set lock_timeout = '1s'".to_owned(),
        "set max_parallel_workers_per_gather = 0".to_owned(),
    ]
}

pub fn query(search: &ValueSearch, table: &SearchTable) -> Option<TableSearch> {
    let mut columns = Vec::new();
    let mut conditions = Vec::new();
    for column in &table.columns {
        if let Some(condition) = condition(search, column) {
            columns.push(column.name.clone());
            conditions.push(condition);
        }
    }
    if conditions.is_empty() {
        return None;
    }
    let key: Vec<_> = match table.key.is_empty() {
        true => vec!["ctid".to_owned()],
        false => table.key.iter().map(|name| identifier(name)).collect(),
    };
    let mut wanted: Vec<_> = key.iter().map(|name| format!("{name}::text")).collect();
    for (column, condition) in columns.iter().zip(&conditions) {
        let name = identifier(column);
        wanted.push(format!(
            "case when {condition} then left({name}::text, {SHOWN}) end"
        ));
    }
    let sql = format!(
        "select {}\nfrom only {}\nwhere {}\nlimit {}",
        wanted.join(",\n    "),
        qualified(&table.name.schema, &table.name.name),
        conditions.join("\n    or "),
        search.rows_per_table
    );
    Some(TableSearch {
        sql,
        key,
        key_types: Vec::new(),
        columns,
        any: None,
    })
}

/// `None` if the column can't hold the value, so there is no need to look.
fn condition(search: &ValueSearch, column: &SearchColumn) -> Option<String> {
    let kind = SearchType::of(column.category)?;
    if !search.types.contains(&kind) {
        return None;
    }
    let (name, text) = (identifier(&column.name), search.text.as_str());
    let has_only = |allowed: &str| {
        text.chars()
            .all(|c| c.is_ascii_digit() || allowed.contains(c.to_ascii_lowercase()))
    };
    let is_possible = search.kind == MatchKind::Pattern
        || match kind {
            SearchType::Number => has_only("+-.,e$"),
            SearchType::Uuid => has_only("abcdef-") && text.len() <= 36,
            _ => true,
        };
    if !is_possible {
        return None;
    }
    let as_text = match column.type_name.as_str() {
        "text" | "character varying" => name.clone(),
        _ => format!("{name}::text"),
    };
    Some(match search.kind {
        MatchKind::Equals => match kind {
            // These forms can use an index.
            SearchType::Number if fits(&column.type_name, text) => {
                format!("{name} = {}", literal(text))
            }
            SearchType::Number => return None,
            SearchType::Uuid => match is_uuid(text) {
                true => format!("{name} = {}", literal(text)),
                false => return None,
            },
            SearchType::Text if search.case_sensitive => format!("{name} = {}", literal(text)),
            _ if search.case_sensitive => format!("{as_text} = {}", literal(text)),
            _ => format!("lower({as_text}) = lower({})", literal(text)),
        },
        MatchKind::Pattern => {
            let operator = if search.case_sensitive { "~" } else { "~*" };
            format!("{as_text} {operator} {}", literal(text))
        }
        MatchKind::Contains | MatchKind::StartsWith => {
            let start = if search.kind == MatchKind::Contains {
                "%"
            } else {
                ""
            };
            let pattern = format!("{start}{}%", escape(text));
            let operator = if search.case_sensitive {
                "like"
            } else {
                "ilike"
            };
            format!("{as_text} {operator} {}", literal(&pattern))
        }
    })
}

/// So that `%` and `_` stand for themselves.
fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether the server can read the text as this type. It would refuse the
/// whole query otherwise.
fn fits(type_name: &str, text: &str) -> bool {
    match type_name {
        "smallint" => text.parse::<i16>().is_ok(),
        "integer" => text.parse::<i32>().is_ok(),
        "bigint" => text.parse::<i64>().is_ok(),
        "oid" => text.parse::<u32>().is_ok(),
        "numeric" | "double precision" => text.parse::<f64>().is_ok_and(f64::is_finite),
        "real" => text.parse::<f32>().is_ok_and(f32::is_finite),
        _ => false,
    }
}

fn is_uuid(text: &str) -> bool {
    uuid::Uuid::parse_str(text).is_ok() && text.len() >= 32 && !text.starts_with("urn")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn search(text: &str, kind: MatchKind) -> ValueSearch {
        ValueSearch {
            text: text.into(),
            kind,
            case_sensitive: false,
            types: SearchType::ALL.to_vec(),
            rows_per_table: 5,
            time_per_table: Duration::from_secs(3),
        }
    }

    fn column(name: &str, type_name: &str) -> SearchColumn {
        SearchColumn {
            name: name.into(),
            type_name: type_name.into(),
            category: PostgresDialect.type_category(type_name),
        }
    }

    fn table() -> SearchTable {
        SearchTable {
            name: ObjectName::new("s", "t"),
            columns: vec![
                column("id", "integer"),
                column("Name", "text"),
                column("key", "uuid"),
                column("data", "jsonb"),
                column("raw", "bytea"),
            ],
            key: vec!["id".into()],
            ..SearchTable::default()
        }
    }

    #[test]
    fn only_looks_where_the_value_can_be() {
        let columns = |search: &ValueSearch| query(search, &table()).map(|query| query.columns);
        assert_eq!(
            columns(&search("otter", MatchKind::Contains)).unwrap(),
            ["Name", "data"]
        );
        assert_eq!(
            columns(&search("42", MatchKind::Equals)).unwrap(),
            ["id", "Name", "data"]
        );
        // Too large for the column.
        assert_eq!(
            columns(&search("99999999999", MatchKind::Equals)).unwrap(),
            ["Name", "data"]
        );
        let numbers = ValueSearch {
            types: vec![SearchType::Number],
            ..search("otter", MatchKind::Contains)
        };
        assert_eq!(columns(&numbers), None);
    }

    #[test]
    fn builds_a_query() {
        let found = query(&search("5%_\\'", MatchKind::StartsWith), &table()).unwrap();
        assert_eq!(
            found.sql,
            "select \"id\"::text,\n    case when \"Name\" ilike E'5\\\\%\\\\_\\\\\\\\''%' then \
             left(\"Name\"::text, 300) end,\n    case when \"data\"::text ilike \
             E'5\\\\%\\\\_\\\\\\\\''%' then left(\"data\"::text, 300) end\nfrom only \
             \"s\".\"t\"\nwhere \"Name\" ilike E'5\\\\%\\\\_\\\\\\\\''%'\n    or \
             \"data\"::text ilike E'5\\\\%\\\\_\\\\\\\\''%'\nlimit 5"
        );
        let no_key = SearchTable {
            key: Vec::new(),
            ..table()
        };
        let exact = ValueSearch {
            case_sensitive: true,
            ..search("7", MatchKind::Equals)
        };
        let found = query(&exact, &no_key).unwrap();
        assert!(found.sql.starts_with("select ctid::text,"));
        assert!(
            found
                .sql
                .contains("where \"id\" = '7'\n    or \"Name\" = '7'"),
            "{}",
            found.sql
        );
    }
}
