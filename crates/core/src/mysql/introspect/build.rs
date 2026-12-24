use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use super::{
    Answers, Contents, Roles,
    repair::{Repaired, decoded},
};
use crate::{
    Dialect as _, Row, Rows,
    catalog::*,
    data::{Reference, TableDetails},
    mysql::{
        ddl::{NOT_VERSIONED, VERSIONED, definer, qualified_calls, references},
        dialect::{MySqlDialect, is_approximate, labels},
    },
};

pub(super) fn catalog(answers: &Answers, wanted: &Schemas) -> Catalog {
    let system = ["information_schema", "mysql", "performance_schema", "sys"];
    let schemas = answers.schemas.iter().map(|row| {
        let name = row.text(0).to_owned();
        let system = system.contains(&name.to_ascii_lowercase().as_str());
        Schema {
            system,
            loaded: match wanted {
                Schemas::None => false,
                Schemas::User => !system,
                Schemas::Named(names) => names.contains(&name),
            },
            name,
            collation: filled(row, 1),
            comment: filled(row, 2),
            ..Schema::default()
        }
    });
    let mut schemas: Vec<_> = schemas.collect();
    schemas.sort_by(|a, b| a.name.cmp(&b.name));
    for contents in &answers.contents {
        fill(&mut schemas, contents, answers.is_maria);
    }
    Catalog {
        schemas: schemas.into_iter().map(Arc::new).collect(),
        server: answers.roles.as_ref().map(|rows| {
            Arc::new(ServerObjects {
                roles: roles(rows),
                ..ServerObjects::default()
            })
        }),
    }
}

pub(super) struct TableParts {
    /// With nothing but the one table.
    pub contents: Contents,
    pub references: Rows,
    pub engines: Rows,
    pub may_delete: bool,
}

pub(super) fn table(name: &ObjectName, parts: &TableParts, is_maria: bool) -> Option<TableDetails> {
    let contents = &parts.contents;
    let relation = tables(contents, is_maria).into_values().next()?;
    let engine = contents.tables.iter().next()?.text(6);
    let keys = keys(&relation, &contents.indexes);
    let mut details = TableDetails {
        name: name.clone(),
        keys,
        is_final: !parts.engines.iter().any(|row| row.text(0) == engine),
        may_delete: parts.may_delete,
        ..TableDetails::default()
    };
    for row in contents.columns.iter() {
        let may = |what: &str| row.text(12).split(',').any(|other| other == what);
        details.may_insert |= may("insert");
        if may("update") {
            details.may_update.insert(row.text(2).to_owned());
        }
        if let Some(labels) = labels(row.text(4)) {
            details.labels.insert(row.text(2).to_owned(), labels);
        }
    }
    let references = groups(&parts.references, 3).map(|rows| Reference {
        table: ObjectName::new(rows[0].text(0), rows[0].text(1)),
        key: foreign_key(&rows, None),
    });
    details.referenced_by = references.collect();
    details.relation = relation;
    Some(details)
}

/// Unique indexes that surely tell all rows apart, the primary key first and
/// then those with the fewest columns.
fn keys(relation: &Relation, indexes: &Rows) -> Vec<Vec<String>> {
    let is_exact = |name: &str| {
        let column = relation.column(name);
        // An approximate number can't be found by what is shown of it.
        column.is_some_and(|column| !column.nullable && !is_approximate(&column.type_name))
    };
    let unique = groups(indexes, 3).filter(|rows| {
        let is_whole = |row: &Row<'_>| row.get(5).is_none() && row.get(4).is_some_and(is_exact);
        !rows[0].bool(3) && rows.iter().all(is_whole)
    });
    let mut keys: Vec<_> = unique
        .map(|rows| {
            let columns: Vec<_> = rows.iter().map(|row| row.text(4).to_owned()).collect();
            (rows[0].text(2) != "PRIMARY", columns)
        })
        .collect();
    keys.sort_by_key(|(is_other, columns)| (*is_other, columns.len()));
    keys.into_iter().map(|(_, columns)| columns).collect()
}

/// Tables with columns that are in an index, but without any index.
pub(super) fn incomplete(contents: &Contents) -> HashSet<(&str, &str)> {
    let mut incomplete: HashSet<_> = contents
        .columns
        .iter()
        .filter(|row| !row.text(14).is_empty())
        .map(|row| (row.text(0), row.text(1)))
        .collect();
    for row in contents.indexes.iter() {
        incomplete.remove(&(row.text(0), row.text(1)));
    }
    incomplete
}

/// Tables by schema and name, as nothing here has a number.
type Tables<'a> = HashMap<(&'a str, &'a str), Relation>;

/// A schema created since the list was read is left for the next time.
fn find<'a>(schemas: &'a mut [Schema], name: &str) -> Option<&'a mut Schema> {
    let ix = schemas.binary_search_by(|schema| schema.name.as_str().cmp(name));
    schemas.get_mut(ix.ok()?)
}

fn fill(schemas: &mut [Schema], contents: &Contents, is_maria: bool) {
    for ((name, _), relation) in tables(contents, is_maria) {
        if let Some(schema) = find(schemas, name) {
            schema.relations.push(relation);
        }
    }
    let mut parameters: HashMap<_, Vec<Row<'_>>> = HashMap::new();
    for row in contents.parameters.iter() {
        let routine = (row.text(0), row.text(1), row.text(2));
        parameters.entry(routine).or_default().push(row);
    }
    let mut granted: HashMap<_, Vec<Grant>> = HashMap::new();
    for row in contents.routine_privileges.iter().flat_map(Rows::iter) {
        // These don't keep the case of the name.
        let routine = (row.text(0), row.text(1).to_lowercase(), row.text(2));
        granted.entry(routine).or_default().extend(rights(row));
    }
    for row in contents.routines.iter() {
        if let Some(schema) = find(schemas, row.text(0)) {
            let key = (row.text(0), row.text(1), row.text(2));
            let parameters = parameters.get(&key).map_or(&[][..], Vec::as_slice);
            let mut routine = routine(row, parameters, &contents.repaired);
            let key = (row.text(0), row.text(1).to_lowercase(), row.text(2));
            routine.privileges = Privileges {
                granted: granted.remove(&key).unwrap_or_default(),
                unread: contents.routine_privileges.is_none(),
                ..Privileges::default()
            };
            schema.routines.push(routine);
        }
    }
    for row in contents.events.iter() {
        if let Some(schema) = find(schemas, row.text(0)) {
            schema.events.push(event(row, &contents.repaired));
        }
    }
    let types: HashMap<_, _> = contents
        .sequence_types
        .iter()
        .map(|row| ((row.text(0), row.text(1)), row.text(2)))
        .collect();
    let details: HashMap<_, _> = contents
        .sequences
        .iter()
        .flat_map(Rows::iter)
        .map(|row| ((row.text(0), row.text(1)), row))
        .collect();
    let sequences = contents
        .tables
        .iter()
        .filter(|row| row.text(2) == "SEQUENCE");
    for row in sequences {
        if let Some(schema) = find(schemas, row.text(0)) {
            let key = (row.text(0), row.text(1));
            let type_name = types.get(&key).copied().unwrap_or("bigint");
            let details = details.get(&key).copied();
            schema.sequences.push(sequence(row, type_name, details));
        }
    }
    for row in contents.schema_privileges.iter() {
        if let Some(schema) = find(schemas, &row.text(0).replace('\\', "")) {
            schema.privileges.granted.push(grant(row));
        }
    }
    for schema in schemas {
        schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
        schema
            .routines
            .sort_by(|a, b| (&a.name, &a.signature).cmp(&(&b.name, &b.signature)));
        schema.sequences.sort_by(|a, b| a.name.cmp(&b.name));
        schema.events.sort_by(|a, b| a.name.cmp(&b.name));
    }
}

/// Rows that follow each other and agree in their first cells.
fn groups<'a>(rows: &'a Rows, cells: usize) -> impl Iterator<Item = Vec<Row<'a>>> {
    let mut rows = rows.iter().peekable();
    std::iter::from_fn(move || {
        let first = rows.next()?;
        let mut group = vec![first];
        while let Some(next) =
            rows.next_if(|next| (0..cells).all(|cell| next.text(cell) == first.text(cell)))
        {
            group.push(next);
        }
        Some(group)
    })
}

/// Hands each row to the table its first two cells name.
fn each<'a>(tables: &mut Tables<'a>, rows: &'a Rows, add: impl Fn(&mut Relation, Row<'a>)) {
    for row in rows.iter() {
        if let Some(table) = tables.get_mut(&(row.text(0), row.text(1))) {
            add(table, row);
        }
    }
}

fn tables(contents: &Contents, is_maria: bool) -> Tables<'_> {
    let mut tables = Tables::new();
    let mut collations = HashMap::new();
    for row in contents.tables.iter() {
        let key = (row.text(0), row.text(1));
        if row.text(2) != "SEQUENCE" {
            collations.insert(key, row.text(5));
            tables.insert(key, relation(row));
        }
    }
    each(&mut tables, &contents.views, |table, row| {
        table.definition = filled(row, 2).map(|sql| qualified_calls(&sql, row.text(0)));
        table.owner = row.text(3).to_owned();
        let usual = ["", "UNDEFINED", "DEFINER", "NONE"];
        let options = [
            ("algorithm", 7),
            ("security", 4),
            ("check_option", 5),
            ("collation_connection", 6),
        ];
        let options = options.map(|(name, cell)| (name, row.text(cell)));
        let options = options.iter().filter(|(_, value)| !usual.contains(value));
        table.options = options
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let needs = table.definition.iter().flat_map(|sql| references(sql));
        table.depends_on = needs.collect();
    });
    each(&mut tables, &contents.columns, |table, row| {
        let collation = collations.get(&(row.text(0), row.text(1)));
        let mut column = column(row, is_maria);
        // Views and columns that follow their table say nothing new.
        if table.kind == RelationKind::View || collation.copied() == column.collation.as_deref() {
            column.collation = None;
        }
        table.columns.push(column);
    });
    each(&mut tables, &contents.checks, |table, row| {
        let mut check = check(row, is_maria);
        // One that was written with a column.
        if row.bool(5) {
            let name = checked_column(table, row);
            let condition = expression(row.text(3), is_maria);
            let mut columns = table.columns.iter_mut();
            let column = columns.find(|column| column.name == name);
            if let Some(column) = column
                && column.type_name == "longtext"
                && condition == format!("json_valid({})", quoted(&name))
            {
                column.type_name = "json".into();
                column.category = MySqlDialect.type_category("json");
                column.collation = None;
                return;
            }
            check.columns = vec![name.clone()];
            check.name = name;
        }
        table.constraints.push(check);
    });
    for rows in groups(&contents.partitions, 2) {
        if let Some(table) = tables.get_mut(&(rows[0].text(0), rows[0].text(1))) {
            table.kind = RelationKind::PartitionedTable;
            table.partition_key = Some(format!("{} ({})", rows[0].text(2), rows[0].text(3)));
            table.partitions = partitions(&rows);
        }
    }
    each(&mut tables, &contents.table_privileges, |table, row| {
        table.privileges.granted.push(grant(row));
    });
    each(&mut tables, &contents.column_privileges, |table, row| {
        let mut columns = table.columns.iter_mut();
        if let Some(column) = columns.find(|column| column.name == row.text(2)) {
            column.privileges.granted.push(grant(row));
        }
    });
    each(&mut tables, &contents.triggers, |table, row| {
        table.triggers.push(trigger(row, &contents.repaired));
    });

    for rows in groups(&contents.indexes, 3) {
        if let Some(table) = tables.get_mut(&(rows[0].text(0), rows[0].text(1))) {
            let index = index(&rows, is_maria);
            if index.unique {
                table.constraints.push(unique(&index, &rows, is_maria));
            }
            table.indexes.push(index);
        }
    }
    let rules: HashMap<_, _> = contents
        .key_rules
        .iter()
        .map(|row| ((row.text(0), row.text(1), row.text(2)), row))
        .collect();
    for rows in groups(&contents.key_columns, 3) {
        let (schema, name) = (rows[0].text(0), rows[0].text(1));
        if let Some(table) = tables.get_mut(&(schema, name)) {
            let rules = rules.get(&(schema, name, rows[0].text(2)));
            table.foreign_keys.push(foreign_key(&rows, rules.copied()));
        }
    }
    for table in tables.values_mut() {
        table.constraints.sort_by(|a, b| a.name.cmp(&b.name));
        table.foreign_keys.sort_by(|a, b| a.name.cmp(&b.name));
        table.indexes.sort_by(|a, b| a.name.cmp(&b.name));
    }
    for key in incomplete(contents) {
        tables.remove(&key);
    }
    // Created while this was read, so its columns aren't known. A view without
    // any is one that doesn't work.
    tables.retain(|_, table| table.kind == RelationKind::View || !table.columns.is_empty());
    tables
}

fn quoted(name: &str) -> String {
    MySqlDialect.quote_identifier(name)
}

fn filled(row: Row<'_>, cell: usize) -> Option<String> {
    row.string(cell).filter(|text| !text.is_empty())
}

/// MySQL returns expressions as they would stand inside a string, in the wrong
/// encoding.
fn expression(text: &str, is_maria: bool) -> String {
    if is_maria {
        return text.to_owned();
    }
    let decoded = decoded(text);
    let text = decoded.as_deref().unwrap_or(text);
    if !text.contains('\\') {
        return text.to_owned();
    }
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        plain.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('0') => '\0',
                Some(other) => other,
                None => '\\',
            },
            c => c,
        });
    }
    plain
}

fn relation(row: Row<'_>) -> Relation {
    let is_view = row.text(2).ends_with("VIEW");
    let mut options = Vec::new();
    if !is_view {
        let fields = [("engine", 6), ("collate", 5)];
        let fields = fields.map(|(name, cell)| Some(format!("{name}={}", filled(row, cell)?)));
        options.extend(fields.into_iter().flatten());
        let others = row.text(7).split_whitespace();
        options.extend(others.filter(|o| *o != "partitioned").map(str::to_owned));
        if row.text(2) == "SYSTEM VERSIONED" {
            options.push(VERSIONED.to_owned());
        }
    }
    Relation {
        name: row.text(1).to_owned(),
        kind: match is_view {
            true => RelationKind::View,
            false => RelationKind::Table,
        },
        // For a view it only says so.
        comment: filled(row, 3).filter(|_| !is_view),
        estimated_rows: row.parse(4),
        options,
        ..Relation::default()
    }
}

fn column(row: Row<'_>, is_maria: bool) -> Column {
    let extra = row.text(7);
    let has = |what: &str| extra.to_ascii_uppercase().contains(what);
    let computed = expression(row.text(8), is_maria);
    let type_name = row.text(4).to_owned();
    let mut options = Vec::new();
    options.extend(row.get(13).map(|srid| format!("SRID {srid}")));
    for option in [NOT_VERSIONED, "INVISIBLE"] {
        if has(option) {
            options.push(option.to_owned());
        }
    }
    Column {
        options,
        name: row.text(2).to_owned(),
        number: row.parse(3).unwrap_or_default(),
        category: MySqlDialect.type_category(&type_name),
        nullable: row.text(5) == "YES",
        default: default(row, is_maria),
        generated: match () {
            () if has("AUTO_INCREMENT") => Generated::IdentityByDefault,
            () if has("VIRTUAL GENERATED") => Generated::Virtual(computed),
            () if has("STORED GENERATED") || has("PERSISTENT") => Generated::Stored(computed),
            () => Generated::No,
        },
        collation: row.string(9),
        comment: filled(row, 10),
        type_name,
        ..Column::default()
    }
}

/// What follows `default` in a definition, which includes `on update`.
fn default(row: Row<'_>, is_maria: bool) -> Option<String> {
    let extra = row.text(7);
    let on_update = extra
        .to_ascii_lowercase()
        .find("on update")
        .map(|at| &extra[at..]);
    let value = row.get(6).filter(|text| !is_maria || *text != "NULL");
    let value = value.map(|text| {
        // MariaDB writes it as SQL, but MySQL gives the bare text.
        let is_expression = extra.contains("DEFAULT_GENERATED");
        let category = MySqlDialect.type_category(row.text(4));
        if is_maria || text.starts_with("b'") && row.text(11) == "bit" {
            text.to_owned()
        } else if let Some(bytes) = text.strip_prefix("0x")
            && matches!(row.text(11), "binary" | "varbinary")
        {
            // MySQL itself cuts them off at the first zero.
            format!("x'{bytes}'")
        } else if is_expression {
            let text = expression(text, is_maria);
            match text.starts_with("CURRENT_TIMESTAMP") {
                true => text,
                false => format!("({text})"),
            }
        } else if category == crate::TypeCategory::Number {
            text.to_owned()
        } else {
            MySqlDialect.quote_literal(text)
        }
    });
    match (value, on_update) {
        (value, None) => value,
        (value, Some(on_update)) => Some(format!(
            "{} {on_update}",
            value.as_deref().unwrap_or("NULL")
        )),
    }
}

/// `` `a`(10) DESC ``, or an expression.
fn index_part(row: Row<'_>, is_maria: bool) -> String {
    let mut part = match row.get(4) {
        Some(column) => quoted(column),
        None => format!("({})", expression(row.text(8), is_maria)),
    };
    // For a spatial index, it is the size of a rectangle.
    if let Some(length) = row.get(5).filter(|_| row.text(7) != "SPATIAL") {
        part.push_str(&format!("({length})"));
    }
    if row.text(6) == "D" {
        part.push_str(" DESC");
    }
    part
}

fn index_parts(rows: &[Row<'_>], is_maria: bool) -> String {
    let parts: Vec<_> = rows.iter().map(|row| index_part(*row, is_maria)).collect();
    parts.join(", ")
}

fn index(rows: &[Row<'_>], is_maria: bool) -> Index {
    let row = rows[0];
    let (name, method) = (row.text(2), row.text(7));
    let unique = !row.bool(3);
    let parts = index_parts(rows, is_maria);
    let table = MySqlDialect.qualified_name(row.text(0), row.text(1));
    let mut definition = match (name, method) {
        ("PRIMARY", _) => format!("ALTER TABLE {table} ADD PRIMARY KEY ({parts})"),
        (_, "FULLTEXT" | "SPATIAL" | "VECTOR") => {
            format!(
                "CREATE {method} INDEX {} ON {table} ({parts})",
                quoted(name)
            )
        }
        _ => {
            let kind = if unique { "UNIQUE " } else { "" };
            let name = quoted(name);
            format!("CREATE {kind}INDEX {name} ON {table} ({parts}) USING {method}")
        }
    };
    let used = row.bool(9);
    if !used {
        definition.push_str(if is_maria { " IGNORED" } else { " INVISIBLE" });
    }
    let comment = filled(row, 10);
    definition.extend(comment.as_deref().map(comment_clause));
    Index {
        name: name.to_owned(),
        method: method.to_ascii_lowercase(),
        unique,
        primary: name == "PRIMARY",
        // One that the server ignores is as good as none.
        valid: used,
        comment,
        columns: rows.iter().map(|row| row.string(4)).collect(),
        keys: rows
            .iter()
            .map(|row| {
                let part = index_part(*row, is_maria);
                let descending = row.text(6) == "D";
                IndexKey {
                    expression: match descending {
                        true => part.trim_end_matches(" DESC").to_owned(),
                        false => part,
                    },
                    descending,
                    ..IndexKey::default()
                }
            })
            .collect(),
        definition,
        ..Index::default()
    }
}

/// In MySQL, a unique index and a unique constraint are the same thing.
fn unique(index: &Index, rows: &[Row<'_>], is_maria: bool) -> Constraint {
    let parts = index_parts(rows, is_maria);
    Constraint {
        name: index.name.clone(),
        kind: match index.primary {
            true => ConstraintKind::PrimaryKey,
            false => ConstraintKind::Unique,
        },
        columns: index.columns.iter().flatten().cloned().collect(),
        definition: match index.primary {
            true => format!("PRIMARY KEY ({parts})"),
            false => format!("UNIQUE KEY {} ({parts})", quoted(&index.name)),
        },
        validated: true,
        ..Constraint::default()
    }
}

/// The column whose check this is. It has the name of the column, but MariaDB
/// doesn't notice if somebody renames that.
fn checked_column(table: &Relation, row: Row<'_>) -> String {
    let (listed, condition) = (row.text(2), row.text(3));
    let is_there = |name: &str| table.columns.iter().any(|column| column.name == name);
    let mut others = table.columns.iter().map(|column| &column.name);
    let found = match is_there(listed) {
        // Another column can have the old name by now.
        true => others.find(|name| condition == format!("json_valid({})", quoted(name))),
        false => others.find(|name| condition.contains(&quoted(name))),
    };
    found.map_or(listed, String::as_str).to_owned()
}

fn check(row: Row<'_>, is_maria: bool) -> Constraint {
    let condition = expression(row.text(3), is_maria);
    let enforced = row.text(4) == "YES";
    let mut definition = match condition.starts_with('(') && !is_maria {
        true => format!("CHECK {condition}"),
        false => format!("CHECK ({condition})"),
    };
    if !enforced {
        definition.push_str(" NOT ENFORCED");
    }
    Constraint {
        name: row.text(2).to_owned(),
        kind: ConstraintKind::Check,
        definition,
        validated: enforced,
        ..Constraint::default()
    }
}

fn action(rule: &str) -> ForeignKeyAction {
    match rule {
        "CASCADE" => ForeignKeyAction::Cascade,
        "RESTRICT" => ForeignKeyAction::Restrict,
        "SET NULL" => ForeignKeyAction::SetNull,
        "SET DEFAULT" => ForeignKeyAction::SetDefault,
        _ => ForeignKeyAction::NoAction,
    }
}

fn foreign_key(rows: &[Row<'_>], rules: Option<Row<'_>>) -> ForeignKey {
    let row = rows[0];
    let list = |cell: usize| {
        let names: Vec<_> = rows.iter().map(|row| quoted(row.text(cell))).collect();
        names.join(", ")
    };
    let (update, delete) = rules.map_or(("", ""), |row| (row.text(3), row.text(4)));
    let mut definition = format!(
        "FOREIGN KEY ({}) REFERENCES {} ({})",
        list(3),
        MySqlDialect.qualified_name(row.text(4), row.text(5)),
        list(6),
    );
    for (event, rule) in [("DELETE", delete), ("UPDATE", update)] {
        if !matches!(rule, "" | "NO ACTION") {
            definition.push_str(&format!(" ON {event} {rule}"));
        }
    }
    ForeignKey {
        name: row.text(2).to_owned(),
        columns: rows.iter().map(|row| row.text(3).to_owned()).collect(),
        references: ObjectName::new(row.text(4), row.text(5)),
        referenced_columns: rows.iter().map(|row| row.text(6).to_owned()).collect(),
        on_update: action(update),
        on_delete: action(delete),
        definition,
        validated: true,
        ..ForeignKey::default()
    }
}

/// ` COMMENT 'text'`
pub(in crate::mysql) fn comment_clause(text: &str) -> String {
    format!(" COMMENT {}", MySqlDialect.quote_literal(text))
}

/// What `PARTITION BY` needs, or `None` if the server keeps that to itself.
fn partitions(rows: &[Row<'_>]) -> Option<String> {
    let row = rows[0];
    let method = row.text(2);
    if method.starts_with("SYSTEM_TIME") {
        return None;
    }
    let mut clause = format!("PARTITION BY {method} ({})", row.text(3));
    let parts: Vec<_> = rows
        .chunk_by(|a, b| a.text(4) == b.text(4))
        .map(|parts| (parts[0], parts))
        .collect();
    let has_parts = row.get(7).is_some();
    // Without names of their own, their number says it all.
    let plain_parts = parts.iter().all(|(row, parts)| {
        let mut names = parts.iter().enumerate();
        names.all(|(ix, part)| part.text(9) == format!("{}sp{ix}", row.text(4)))
    });
    if has_parts {
        clause.push_str(&format!(
            "\nSUBPARTITION BY {} ({})",
            row.text(7),
            row.text(8)
        ));
        if plain_parts {
            clause.push_str(&format!("\nSUBPARTITIONS {}", parts[0].1.len()));
        }
    }
    let is_plain = |(ix, (row, _)): (usize, &(Row<'_>, _))| {
        row.text(4) == format!("p{ix}") && row.get(5).is_none() && row.text(6).is_empty()
    };
    if parts.iter().enumerate().all(is_plain) && !has_parts {
        clause.push_str(&format!("\nPARTITIONS {}", parts.len()));
        return Some(clause);
    }
    let parts = parts.iter().map(|(row, parts)| {
        let mut part = format!("PARTITION {}", quoted(row.text(4)));
        part.push_str(&match (method, row.get(5)) {
            (_, None) => String::new(),
            ("RANGE", Some("MAXVALUE")) => " VALUES LESS THAN MAXVALUE".to_owned(),
            (_, Some("DEFAULT")) => " DEFAULT".to_owned(),
            (method, Some(values)) if method.starts_with("RANGE") => {
                format!(" VALUES LESS THAN ({values})")
            }
            (_, Some(values)) => format!(" VALUES IN ({values})"),
        });
        if let Some(comment) = filled(*row, 6) {
            part.push_str(&comment_clause(&comment));
        }
        if has_parts && !plain_parts {
            let names = parts.iter().map(|part| part.text(9));
            let names: Vec<_> = names
                .map(|name| format!("SUBPARTITION {}", quoted(name)))
                .collect();
            part.push_str(&format!(" ({})", names.join(", ")));
        }
        part
    });
    let parts: Vec<_> = parts.collect();
    clause.push_str(&format!("\n(\n  {}\n)", parts.join(",\n  ")));
    Some(clause)
}

/// Only those the server tells.
fn settings<const N: usize>(values: [(&str, Option<&str>); N]) -> Vec<String> {
    let values = values.into_iter();
    values
        .filter_map(|(name, value)| Some(format!("{name}={}", value?)))
        .collect()
}

/// ` CHARACTER SET latin1 COLLATE latin1_bin` for a parameter or result, if it
/// is a text.
fn collation_clause(row: Row<'_>, [set, collation]: [usize; 2]) -> Option<String> {
    let (set, collation) = (filled(row, set)?, filled(row, collation)?);
    Some(format!(" CHARACTER SET {set} COLLATE {collation}"))
}

/// The text in a cell, or what it should have been.
fn body<'a>(row: Row<'a>, cell: usize, repaired: &'a Repaired) -> &'a str {
    let text = row.text(cell);
    repaired.get(text).map_or(text, String::as_str)
}

fn trigger(row: Row<'_>, repaired: &Repaired) -> Trigger {
    let name = row.text(2);
    let definition = format!(
        "CREATE {}TRIGGER {} {} {} ON {} FOR EACH ROW\n{}",
        definer(row.text(6)),
        MySqlDialect.qualified_name(row.text(0), name),
        row.text(3),
        row.text(4),
        MySqlDialect.qualified_name(row.text(0), row.text(1)),
        body(row, 5, repaired),
    );
    Trigger {
        name: name.to_owned(),
        enabled: true,
        definition,
        settings: settings([
            ("sql_mode", row.get(7)),
            ("collation_connection", row.get(8)),
        ]),
        ..Trigger::default()
    }
}

fn routine(row: Row<'_>, parameters: &[Row<'_>], repaired: &Repaired) -> Routine {
    let kind = match row.text(2) {
        "PROCEDURE" => RoutineKind::Procedure,
        _ => RoutineKind::Function,
    };
    // With a collation for every text, or only for those that aren't usual.
    let arguments = |every: bool| {
        let arguments = parameters.iter().map(|parameter| {
            let mode = match (kind, parameter.get(3)) {
                (RoutineKind::Procedure, Some(mode)) => format!("{mode} "),
                _ => String::new(),
            };
            let name = MySqlDialect.identifier(parameter.text(4));
            let collation = collation_clause(*parameter, [6, 7])
                .filter(|_| every || parameter.text(7) != row.text(12));
            let collation = collation.unwrap_or_default();
            format!("{mode}{name} {}{collation}", parameter.text(5))
        });
        arguments.collect::<Vec<_>>().join(", ")
    };
    let types: Vec<_> = parameters.iter().map(|row| row.text(5)).collect();
    let returns = filled(row, 3).filter(|_| kind == RoutineKind::Function);
    let comment = filled(row, 5);
    let name = row.text(1);
    let definition = filled(row, 9).map(|_| {
        let mut lines = vec![format!(
            "CREATE {}{} {}({})",
            definer(row.text(4)),
            row.text(2),
            MySqlDialect.qualified_name(row.text(0), name),
            // Without it, they get that of the database the session is in.
            arguments(true),
        )];
        let collation = collation_clause(row, [13, 14]).unwrap_or_default();
        lines.extend(
            returns
                .as_ref()
                .map(|returns| format!("RETURNS {returns}{collation}")),
        );
        if row.text(6) == "YES" {
            lines.push("DETERMINISTIC".into());
        }
        if !matches!(row.text(7), "" | "CONTAINS SQL") {
            lines.push(row.text(7).to_owned());
        }
        if row.text(8) == "INVOKER" {
            lines.push("SQL SECURITY INVOKER".into());
        }
        let comment = comment.as_deref();
        lines.extend(comment.map(|text| format!("COMMENT {}", MySqlDialect.quote_literal(text))));
        lines.push(body(row, 9, repaired).to_owned());
        lines.join("\n")
    });
    Routine {
        name: name.to_owned(),
        kind,
        owner: row.text(4).to_owned(),
        arguments: arguments(false),
        signature: types.join(", "),
        returns,
        language: "SQL".into(),
        comment,
        definition,
        settings: settings([
            ("sql_mode", row.get(10)),
            ("collation_connection", row.get(11)),
        ]),
        ..Routine::default()
    }
}

fn event(row: Row<'_>, repaired: &Repaired) -> Event {
    let literal = |cell: usize| row.get(cell).map(|text| MySqlDialect.quote_literal(text));
    let schedule = match literal(4) {
        Some(at) => format!("AT {at}"),
        None => {
            // `1`, or `'1:30'` for two units at once.
            let amount = match row.text(5) {
                number if number.bytes().all(|b| b.is_ascii_digit()) => number.to_owned(),
                other => MySqlDialect.quote_literal(other.trim_matches('\'')),
            };
            let mut schedule = format!("EVERY {amount} {}", row.text(6));
            for (word, cell) in [("STARTS", 7), ("ENDS", 8)] {
                if let Some(moment) = literal(cell) {
                    schedule.push_str(&format!(" {word} {moment}"));
                }
            }
            schedule
        }
    };
    let enabled = row.text(9) == "ENABLED";
    let comment = filled(row, 11);
    let mut definition = format!(
        "CREATE {}EVENT {}\nON SCHEDULE {schedule}\nON COMPLETION {}",
        definer(row.text(2)),
        MySqlDialect.qualified_name(row.text(0), row.text(1)),
        row.text(10),
    );
    definition.push_str(match row.text(9) {
        "ENABLED" => "",
        // This server copies another, where the event runs.
        "SLAVESIDE_DISABLED" => "\nDISABLE ON SLAVE",
        "REPLICA_SIDE_DISABLED" => "\nDISABLE ON REPLICA",
        _ => "\nDISABLE",
    });
    if let Some(comment) = &comment {
        definition.push_str(&format!(
            "\nCOMMENT {}",
            MySqlDialect.quote_literal(comment)
        ));
    }
    definition.push_str(&format!("\nDO {}", body(row, 12, repaired)));
    Event {
        name: row.text(1).to_owned(),
        owner: row.text(2).to_owned(),
        schedule,
        enabled,
        comment,
        definition,
        settings: settings([
            ("sql_mode", row.get(13)),
            ("collation_connection", row.get(14)),
            ("time_zone", row.get(15)),
        ]),
    }
}

fn sequence(table: Row<'_>, type_name: &str, details: Option<Row<'_>>) -> Sequence {
    let number = |cell: usize| {
        let details = details?;
        details.parse(cell)
    };
    Sequence {
        name: table.text(1).to_owned(),
        type_name: type_name.to_owned(),
        start: number(2).unwrap_or(1),
        min: number(3).unwrap_or(1),
        max: number(4).unwrap_or(i64::MAX - 1),
        increment: number(5).unwrap_or(1),
        cycles: details.is_some_and(|row| row.bool(6)),
        cache: number(7).unwrap_or(1000),
        comment: filled(table, 3),
        ..Sequence::default()
    }
}

/// Who and what are behind the schema, table, and column.
fn grant(row: Row<'_>) -> Grant {
    Grant {
        role: Some(grantee(row.text(3))),
        privilege: row.text(4).to_owned(),
        grantable: row.bool(5),
    }
}

/// Those of a routine come as one list, such as `Execute,Grant`.
fn rights(row: Row<'_>) -> Vec<Grant> {
    let list: Vec<_> = row.text(5).split(',').collect();
    let role = match row.text(4).is_empty() {
        true => row.text(3).to_owned(),
        false => format!("{}@{}", row.text(3), row.text(4)),
    };
    let grantable = list.contains(&"Grant");
    let rights = list.iter().filter(|right| !matches!(**right, "Grant" | ""));
    let mut rights: Vec<_> = rights
        .map(|right| Grant {
            role: Some(role.clone()),
            privilege: right.to_uppercase(),
            grantable,
        })
        .collect();
    rights.sort();
    rights
}

/// `'root'@'%'` as it is in the list of roles.
fn grantee(quoted: &str) -> String {
    let bare = quoted.strip_prefix('\'').and_then(|q| q.strip_suffix('\''));
    let bare = bare.unwrap_or(quoted);
    // A role of MariaDB has an empty host, or none.
    bare.replacen("'@'", "@", 1)
        .trim_end_matches('@')
        .to_owned()
}

fn roles(rows: &Roles) -> Vec<Role> {
    // A role of MariaDB has no host.
    let full_name = |user: &str, host: &str| match host.is_empty() {
        true => user.to_owned(),
        false => format!("{user}@{host}"),
    };
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows.members.iter() {
        members
            .entry(full_name(row.text(0), row.text(1)))
            .or_default()
            .push(full_name(row.text(2), row.text(3)));
    }
    let mut granted: HashMap<String, Vec<Grant>> = HashMap::new();
    for row in rows.privileges.iter() {
        let grant = grant(row);
        let name = grant.role.clone().unwrap_or_default();
        granted.entry(name).or_default().push(grant);
    }
    let mut roles: Vec<_> = rows
        .users
        .iter()
        .map(|row| {
            let name = full_name(row.text(0), row.text(1));
            let mut member_of = members.remove(&name).unwrap_or_default();
            member_of.sort();
            let memberships = member_of.iter().map(|role| Membership {
                role: role.clone(),
                ..Membership::default()
            });
            Role {
                system: [
                    "mysql.sys",
                    "mysql.session",
                    "mysql.infoschema",
                    "mariadb.sys",
                ]
                .contains(&row.text(0)),
                memberships: memberships.collect(),
                privileges: Privileges {
                    granted: granted.remove(&name).unwrap_or_default(),
                    ..Privileges::default()
                },
                can_login: row.bool(2),
                superuser: row.bool(3),
                create_databases: row.bool(4),
                create_roles: row.bool(5),
                inherits: true,
                replication: row.bool(6),
                connection_limit: row.parse(7).filter(|limit| *limit > 0),
                member_of,
                name,
                ..Role::default()
            }
        })
        .collect();
    roles.sort_by(|a, b| a.name.cmp(&b.name));
    roles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_lose_one_level_of_escapes() {
        let stored = r"concat(`b`,_utf8mb4\'x\\\'y\\\\n\')";
        let plain = r"concat(`b`,_utf8mb4'x\'y\\n')";
        assert_eq!(expression(stored, false), plain);
        assert_eq!(expression(plain, true), plain);
    }
}
