use super::literal;
use crate::{
    Dialect as _, QueryError, Session,
    admin::{MatchKind, SearchColumn, SearchTable, SearchType, TableSearch, ValueSearch},
    catalog::{Introspect, ObjectName, RelationKind, Schemas},
    sqlite::{dialect::SqliteDialect, introspect::introspect},
};

/// Characters shown of a match.
const SHOWN: usize = 300;

pub async fn tables(session: &Session, schemas: &[String]) -> Result<Vec<SearchTable>, QueryError> {
    let what = Introspect {
        schemas: match schemas {
            [] => Schemas::User,
            names => Schemas::Named(names.to_vec()),
        },
        ..Introspect::default()
    };
    let catalog = introspect(session, &what).await?;
    let mut found = Vec::new();
    for schema in &catalog.schemas {
        // Those that keep the index of an FTS table are of no use to anybody.
        let tables = schema.relations.iter();
        let tables =
            tables.filter(|table| table.kind == RelationKind::Table && table.extension.is_none());
        for table in tables {
            let has = |name: &str| table.column(name).is_some();
            let key = match table.primary_key() {
                // An FTS table and the like have none that anybody named.
                Some(key) => key.columns.clone(),
                None if has("rowid") => Vec::new(),
                None => vec!["rowid".to_owned()],
            };
            let columns = table.columns.iter().map(|column| SearchColumn {
                name: column.name.clone(),
                type_name: column.type_name.clone(),
                category: column.category,
            });
            found.push(SearchTable {
                name: ObjectName::new(&schema.name, &table.name),
                rows: table.estimated_rows.map(|rows| rows as f64),
                bytes: None,
                columns: columns.collect(),
                key,
                is_restricted: false,
            });
        }
    }
    Ok(found)
}

pub fn query(search: &ValueSearch, table: &SearchTable) -> Option<TableSearch> {
    let columns: Vec<_> = table
        .columns
        .iter()
        .filter_map(|column| Some((column, condition(search, column)?)))
        .collect();
    if columns.is_empty() {
        return None;
    }
    let quoted = |name: &str| SqliteDialect.quote_identifier(name);
    let type_of = |name: &String| {
        let column = table.columns.iter().find(|column| column.name == *name);
        column.map_or("integer", |column| &column.type_name)
    };
    let printed = |name: &str, type_name: &str| SqliteDialect.printed(&quoted(name), type_name);
    let keys = table.key.iter().map(|name| printed(name, type_of(name)));
    let mut wanted: Vec<_> = keys.collect();
    wanted.extend(columns.iter().map(|(column, condition)| {
        let text = printed(&column.name, &column.type_name);
        format!("case when {condition} then substr({text}, 1, {SHOWN}) end")
    }));
    let conditions: Vec<_> = columns.iter().map(|(_, condition)| &**condition).collect();
    let matching = conditions.join("\n    or ");
    Some(TableSearch {
        sql: format!(
            "select {}\nfrom {}\nwhere {matching}\nlimit {}",
            wanted.join(",\n    "),
            SqliteDialect.qualified_name(&table.name.schema, &table.name.name),
            search.rows_per_table
        ),
        key: table.key.iter().map(|name| quoted(name)).collect(),
        key_types: table.key.iter().map(|n| type_of(n).to_owned()).collect(),
        columns: columns
            .iter()
            .map(|(column, _)| column.name.clone())
            .collect(),
        any: table.key.is_empty().then_some(matching),
    })
}

/// Any column can hold anything, so its type only says whether it was asked
/// for.
fn condition(search: &ValueSearch, column: &SearchColumn) -> Option<String> {
    let kind = SearchType::of(column.category)?;
    if !search.types.contains(&kind) {
        return None;
    }
    let name = SqliteDialect.quote_identifier(&column.name);
    let text = search.text.as_str();
    let as_text = format!("cast({name} as text)");
    // `like` only knows the letters from A to Z.
    let is_simple = text.is_ascii();
    let like = |before: &str, after: &str| {
        let pattern = format!("{before}{}{after}", escape(text));
        format!("{as_text} like {} escape '\\'", literal(&pattern))
    };
    let regexp = |pattern: String| format!("{as_text} regexp {}", literal(&pattern));
    let plain = || regex_escape(text);
    let found = match (search.kind, search.case_sensitive) {
        (MatchKind::Pattern, true) => regexp(text.to_owned()),
        (MatchKind::Pattern, false) => regexp(format!("(?i){text}")),
        (MatchKind::Equals, true) => {
            format!("{as_text} = {} collate binary", literal(text))
        }
        (MatchKind::Contains, true) => format!("instr({as_text}, {}) > 0", literal(text)),
        (MatchKind::StartsWith, true) => format!(
            "substr({as_text}, 1, {}) = {} collate binary",
            text.chars().count(),
            literal(text)
        ),
        (MatchKind::Equals, false) if is_simple => like("", ""),
        (MatchKind::Contains, false) if is_simple => like("%", "%"),
        (MatchKind::StartsWith, false) if is_simple => like("", "%"),
        (MatchKind::Equals, false) => regexp(format!("(?is)^{}$", plain())),
        (MatchKind::Contains, false) => regexp(format!("(?is){}", plain())),
        (MatchKind::StartsWith, false) => regexp(format!("(?is)^{}", plain())),
    };
    // Bytes of a picture that happen to look like text aren't what is meant.
    Some(format!("(typeof({name}) <> 'blob' and {found})"))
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

fn regex_escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
