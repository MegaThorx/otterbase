use std::collections::HashMap;

use super::{identifier, is_maria, literal, qualified};
use crate::{
    Dialect as _, QueryError, ServerInfo, Session,
    admin::{MatchKind, SearchColumn, SearchTable, SearchType, TableSearch, ValueSearch},
    catalog::ObjectName,
    mysql::{MySqlDialect, introspect::SYSTEM},
};

/// Characters shown of a match.
const SHOWN: usize = 300;

pub async fn tables(session: &Session, schemas: &[String]) -> Result<Vec<SearchTable>, QueryError> {
    let names: Vec<_> = schemas.iter().map(|schema| literal(schema)).collect();
    let place = match names.as_slice() {
        [] => format!("not in ({SYSTEM})"),
        [name] => format!("= {name}"),
        _ => format!("in ({})", names.join(", ")),
    };
    let tables = session
        .fetch(&format!(
            "select table_schema, table_name, table_rows, data_length \
             from information_schema.tables where table_schema {place} \
             and table_type in ('BASE TABLE', 'SYSTEM VERSIONED') order by data_length, 1, 2"
        ))
        .await?;
    // Columns that this user may do nothing with aren't listed at all.
    let columns = session
        .fetch(&format!(
            "select table_schema, table_name, column_name, column_type, \
             privileges like '%select%', column_key = 'PRI' \
             from information_schema.columns where table_schema {place} order by 1, 2, \
             ordinal_position"
        ))
        .await?;
    #[derive(Default)]
    struct Columns {
        readable: Vec<SearchColumn>,
        key: Vec<String>,
        is_restricted: bool,
    }
    let mut by_table: HashMap<(&str, &str), Columns> = HashMap::new();
    for row in columns.iter() {
        let table = by_table.entry((row.text(0), row.text(1))).or_default();
        let (name, type_name) = (row.text(2).to_owned(), row.text(3).to_owned());
        table.is_restricted |= !row.bool(4);
        if row.bool(5) {
            table.key.push(name.clone());
        }
        if row.bool(4) {
            table.readable.push(SearchColumn {
                category: MySqlDialect.type_category(&type_name),
                name,
                type_name,
            });
        }
    }
    let tables = tables.iter().map(|row| {
        let (schema, name) = (row.text(0), row.text(1));
        let columns = by_table.remove(&(schema, name)).unwrap_or_default();
        let is_readable = |key: &String| columns.readable.iter().any(|it| it.name == *key);
        let has_key = columns.key.iter().all(is_readable);
        SearchTable {
            name: ObjectName::new(schema, name),
            rows: row.parse(2),
            bytes: row.parse(3),
            is_restricted: columns.is_restricted || columns.readable.is_empty(),
            columns: columns.readable,
            key: if has_key { columns.key } else { Vec::new() },
        }
    });
    Ok(tables.collect())
}

pub fn settings(search: &ValueSearch, server: &ServerInfo) -> Vec<String> {
    let milliseconds = search.time_per_table.as_millis().max(1);
    let limit = match is_maria(server) {
        true => format!(
            "set session max_statement_time = {:.3}",
            milliseconds as f64 / 1000.
        ),
        false => format!("set session max_execution_time = {milliseconds}"),
    };
    vec![
        "set session transaction read only".to_owned(),
        limit,
        "set session lock_wait_timeout = 1".to_owned(),
    ]
}

pub fn query(search: &ValueSearch, table: &SearchTable) -> Option<TableSearch> {
    let mut columns = Vec::new();
    let mut conditions = Vec::new();
    for column in &table.columns {
        if let Some(condition) = condition(search, column) {
            columns.push(column);
            conditions.push(condition);
        }
    }
    if conditions.is_empty() {
        return None;
    }
    let keys = table.key.iter().filter_map(|name| {
        let columns = &mut table.columns.iter();
        columns.find(|column| column.name == *name)
    });
    let keys: Vec<_> = keys.collect();
    let printed =
        |column: &SearchColumn| MySqlDialect.printed(&identifier(&column.name), &column.type_name);
    let mut wanted: Vec<_> = keys.iter().map(|column| printed(column)).collect();
    for (column, condition) in columns.iter().zip(&conditions) {
        let text = printed(column);
        wanted.push(format!(
            "case when {condition} then left({text}, {SHOWN}) end"
        ));
    }
    let matching = conditions.join("\n    or ");
    let sql = format!(
        "select {}\nfrom {}\nwhere {matching}\nlimit {}",
        wanted.join(",\n    "),
        qualified(&table.name.schema, &table.name.name),
        search.rows_per_table
    );
    Some(TableSearch {
        sql,
        key: keys.iter().map(|column| identifier(&column.name)).collect(),
        key_types: keys.iter().map(|column| column.type_name.clone()).collect(),
        columns: columns.iter().map(|column| column.name.clone()).collect(),
        any: keys.is_empty().then_some(matching),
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
            SearchType::Number => has_only("+-.,e"),
            SearchType::DateTime => has_only("-:. "),
            SearchType::Uuid => has_only("abcdef-") && text.len() <= 36,
            _ => true,
        };
    if !is_possible {
        return None;
    }
    let as_text = match kind {
        SearchType::Text => name.clone(),
        _ => format!("cast({name} as char)"),
    };
    // The collation of a column decides what it finds equal, and may ignore
    // accents. What the user chose counts instead.
    let as_text = format!("convert({as_text} using utf8mb4)");
    // Unlike `=`, this minds spaces at the end.
    let like = |pattern: String| match search.case_sensitive {
        true => format!("{as_text} collate utf8mb4_bin like {}", literal(&pattern)),
        false => format!(
            "lower({as_text}) collate utf8mb4_bin like lower({})",
            literal(&pattern)
        ),
    };
    Some(match search.kind {
        MatchKind::Equals if kind == SearchType::Number => {
            text.parse::<f64>()
                .ok()
                .filter(|number| number.is_finite())?;
            // A float never equals the number it shows.
            match column.type_name.starts_with("float") {
                true => like(escape(text)),
                false => format!("{name} = {text}"),
            }
        }
        // The first part can use an index.
        MatchKind::Equals if kind == SearchType::Text && search.case_sensitive => {
            format!("({name} = {} and {})", literal(text), like(escape(text)))
        }
        MatchKind::Equals => like(escape(text)),
        MatchKind::Contains => like(format!("%{}%", escape(text))),
        MatchKind::StartsWith => like(format!("{}%", escape(text))),
        MatchKind::Pattern => {
            let mode = if search.case_sensitive { "" } else { "(?i)" };
            format!(
                "{as_text} collate utf8mb4_bin regexp {}",
                literal(&format!("{mode}{text}"))
            )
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

    fn table(key: &[&str]) -> SearchTable {
        let column = |name: &str, type_name: &str| SearchColumn {
            name: name.into(),
            type_name: type_name.into(),
            category: MySqlDialect.type_category(type_name),
        };
        SearchTable {
            name: ObjectName::new("s", "t"),
            columns: vec![
                column("id", "int"),
                column("Name", "varchar(20)"),
                column("day", "date"),
                column("raw", "blob"),
            ],
            key: key.iter().map(|name| (*name).to_owned()).collect(),
            ..SearchTable::default()
        }
    }

    #[test]
    fn only_looks_where_the_value_can_be() {
        let columns = |text: &str, kind| {
            let query = query(&search(text, kind), &table(&["id"]));
            query.map(|query| query.columns)
        };
        assert_eq!(columns("otter", MatchKind::Contains).unwrap(), ["Name"]);
        assert_eq!(
            columns("2026-01", MatchKind::StartsWith).unwrap(),
            ["id", "Name", "day"]
        );
        // This isn't a number, only made of the same characters.
        assert_eq!(columns("1-2", MatchKind::Equals).unwrap(), ["Name", "day"]);
    }

    #[test]
    fn a_table_without_key_is_searched_again() {
        let wanted = search("5%'", MatchKind::Equals);
        let found = query(&wanted, &table(&[])).unwrap();
        assert!(found.key.is_empty());
        assert_eq!(
            found.any.unwrap(),
            r"lower(convert(`Name` using utf8mb4)) collate utf8mb4_bin like lower('5\\%''')"
        );
        assert_eq!(query(&wanted, &table(&["id"])).unwrap().any, None);
    }
}
