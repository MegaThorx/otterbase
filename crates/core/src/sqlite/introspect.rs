//! Reads the catalog. SQLite keeps the statements that created everything,
//! and pragmas tell what became of their columns.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::{
    definition::{ConstraintText, ForeignKeyText, HeadText, IndexText, Rule, TableText, module},
    dialect::{RULES, SqliteDialect, unquoted},
};
use crate::{
    ColumnInfo, Dialect as _, QueryError, Rows, Session,
    catalog::{
        Catalog, Column, Constraint, ConstraintKind, ForeignKey, ForeignKeyAction, Generated,
        Index, IndexKey, Introspect, NotNull, ObjectKind, ObjectName, ObjectRef, Relation,
        RelationKind, Schema, Schemas, Trigger,
    },
    data::{Reference, TableDetails},
    dialect::{TokenKind, tokens},
};

/// What belongs to SQLite itself.
const OWN: &str = "sqlite";
/// In [`Relation::extension`] of the tables that a virtual table keeps its
/// rows in.
const SHADOW: &str = "virtual table";

/// In [`Relation::options`].
pub(super) const WITHOUT_ROWID: &str = "without rowid";
pub(super) const STRICT: &str = "strict";

/// The answers for one schema.
struct Answers {
    schema: String,
    objects: Rows,
    columns: Vec<Rows>,
    kinds: Rows,
    estimates: Rows,
}

fn quoted(name: &str) -> String {
    SqliteDialect.quote_identifier(name)
}

fn literal(text: &str) -> String {
    SqliteDialect.quote_literal(text)
}

fn objects_query(schema: &str) -> String {
    format!(
        "select type, name, tbl_name, sql from {}.sqlite_schema",
        quoted(schema)
    )
}

fn columns_query(schema: &str) -> String {
    format!(
        "select m.name, {COLUMNS} from {}.sqlite_schema m \
         join pragma_table_xinfo(m.name, {}) x where m.type in ('table', 'view')",
        quoted(schema),
        literal(schema)
    )
}

fn columns_of_query(schema: &str, table: &str) -> String {
    let (schema, table) = (literal(schema), literal(table));
    format!("select {table}, {COLUMNS} from pragma_table_xinfo({table}, {schema}) x")
}

fn kinds_query(schema: &str) -> String {
    let schema = literal(schema);
    format!("select name, type, wr, strict from pragma_table_list where schema = {schema}")
}

/// Reads a schema without a session. `None` if it isn't there.
pub(super) fn read_from(db: &rusqlite::Connection, name: &str) -> Option<Schema> {
    let fetch = |sql: &str| -> rusqlite::Result<Rows> {
        let mut statement = db.prepare(sql)?;
        let width = statement.column_count();
        let read = statement.query_map([], |row| {
            (0..width)
                .map(|ix| {
                    Ok(super::value::show(row.get_ref(ix)?).map(|(text, _)| text.into_owned()))
                })
                .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let read = read.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut rows = Rows::new(Vec::new());
        let cells = read.iter().map(|row| row.iter().map(Option::as_deref));
        rows.push(crate::RowBatch::from_rows(width, cells));
        Ok(rows)
    };
    let objects = fetch(&objects_query(name)).ok()?;
    let columns = match fetch(&columns_query(name)) {
        Ok(rows) => vec![rows],
        Err(_) => objects
            .iter()
            .filter(|row| matches!(row.text(0), "table" | "view"))
            .filter_map(|row| fetch(&columns_of_query(name, row.text(1))).ok())
            .collect(),
    };
    let answers = Answers {
        schema: name.to_owned(),
        columns,
        kinds: fetch(&kinds_query(name)).ok()?,
        objects,
        estimates: Rows::default(),
    };
    Some(schema(&answers, true))
}

const COLUMNS: &str = "x.cid, x.name, x.type, x.\"notnull\", x.dflt_value, x.pk, x.hidden";

async fn read(session: &Session, schema: &str) -> Result<Answers, QueryError> {
    let name = quoted(schema);
    let mut own = session.exclusive().await;
    // All of it as it is at one moment.
    let has_transaction = own.fetch("begin").await.is_ok();
    let mut work = async || {
        let objects = own.fetch(&objects_query(schema)).await?;
        let columns = match own.fetch(&columns_query(schema)).await {
            Ok(rows) => vec![rows],
            // One view that refers to something that is gone spoils it all.
            Err(_) => {
                let mut columns = Vec::new();
                for row in objects
                    .iter()
                    .filter(|row| matches!(row.text(0), "table" | "view"))
                {
                    let one = columns_of_query(schema, row.text(1));
                    columns.extend(own.fetch(&one).await.ok());
                }
                columns
            }
        };
        let kinds = own.fetch(&kinds_query(schema)).await?;
        let has_estimates = objects.iter().any(|row| row.text(1) == "sqlite_stat1");
        let estimates = match has_estimates {
            // Somebody can have put anything into it.
            true => own
                .fetch(&format!(
                    "select tbl, max(cast(stat as integer)) from {name}.sqlite_stat1 group by tbl"
                ))
                .await
                .unwrap_or_default(),
            false => Rows::default(),
        };
        Ok(Answers {
            schema: schema.to_owned(),
            objects,
            columns,
            kinds,
            estimates,
        })
    };
    let result = work().await;
    if has_transaction {
        let _ = own.fetch("commit").await;
    }
    result
}

async fn schemas(session: &Session) -> Result<Vec<String>, QueryError> {
    let rows = session
        .fetch("select name from pragma_database_list where name <> 'temp' order by name")
        .await?;
    Ok(rows.iter().map(|row| row.text(0).to_owned()).collect())
}

async fn on_other_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, QueryError> {
    // Jobs have a thread of their own, which may take its time.
    if tokio::runtime::Handle::try_current().is_err() {
        return Ok(work());
    }
    let result = tokio::task::spawn_blocking(work).await;
    result.map_err(|_| QueryError::new("The catalog couldn't be read."))
}

pub(super) async fn introspect(
    session: &Session,
    what: &Introspect,
) -> Result<Catalog, QueryError> {
    let names = schemas(session).await?;
    let mut answers = Vec::new();
    for name in &names {
        let is_wanted = match &what.schemas {
            Schemas::None => false,
            Schemas::User => true,
            Schemas::Named(wanted) => wanted.contains(name),
        };
        if is_wanted {
            answers.push(read(session, name).await?);
        }
    }
    let what = what.clone();
    on_other_thread(move || {
        let mut read: HashMap<String, Schema> = answers
            .iter()
            .map(|answers| (answers.schema.clone(), schema(answers, what.definitions)))
            .collect();
        if let Some(object) = &what.only {
            for (name, schema) in &mut read {
                narrow(schema, name, object, what.dependents);
            }
        }
        let schemas = names.into_iter().map(|name| {
            let schema = read.remove(&name);
            schema.unwrap_or_else(|| Schema {
                name,
                ..Schema::default()
            })
        });
        Catalog {
            schemas: schemas.map(Into::into).collect(),
            // There is none, so nobody has to look for it again.
            server: what.server_objects.then(Default::default),
        }
    })
    .await
}

/// Every name in a statement, lower case, whatever it stands for.
pub(super) fn names(sql: &str) -> BTreeSet<String> {
    tokens(sql, &RULES)
        .filter(|token| matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier))
        .map(|token| unquoted(&sql[token.range]).to_ascii_lowercase())
        .collect()
}

/// Leaves the object, and with `dependents` whatever a change of it could
/// affect: tables that refer to it, and views and triggers that name it.
fn narrow(schema: &mut Schema, name: &str, object: &ObjectRef, dependents: bool) {
    let is_here = name == object.name.schema;
    if !dependents {
        let is_it = |relation: &Relation| is_here && relation.name == object.name.name;
        return schema.relations.retain(is_it);
    }
    let mut found: BTreeSet<String> = BTreeSet::new();
    if is_here {
        found.insert(object.name.name.to_ascii_lowercase());
    }
    loop {
        let before = found.len();
        for relation in &schema.relations {
            let own = relation.name.to_ascii_lowercase();
            // Another schema can't refer to this one.
            if found.contains(&own) || !is_here {
                continue;
            }
            let refers = relation
                .foreign_keys
                .iter()
                .any(|key| key.references.name.eq_ignore_ascii_case(&object.name.name));
            let mentions = |sql: &str| names(sql).iter().any(|name| found.contains(name));
            let is_view = relation.kind == RelationKind::View;
            let needs = is_view && relation.source.as_deref().is_some_and(mentions);
            let acts = relation
                .triggers
                .iter()
                .any(|trigger| mentions(&trigger.definition));
            if refers || needs || acts {
                found.insert(own);
            }
        }
        if found.len() == before {
            break;
        }
    }
    // And what those need in turn, because a view can only be looked at with
    // all of its tables.
    let known: HashMap<String, &Relation> = schema
        .relations
        .iter()
        .map(|relation| (relation.name.to_ascii_lowercase(), relation))
        .collect();
    let mut open: Vec<String> = found.iter().cloned().collect();
    while let Some(relation) = open.pop().and_then(|name| known.get(&name)) {
        let mut needed = BTreeSet::new();
        if relation.kind == RelationKind::View {
            needed.extend(names(relation.source.as_deref().unwrap_or_default()));
        }
        for trigger in &relation.triggers {
            needed.extend(names(&trigger.definition));
        }
        let keys = relation.foreign_keys.iter();
        needed.extend(keys.map(|key| key.references.name.to_ascii_lowercase()));
        for name in needed {
            if known.contains_key(&name) && found.insert(name.clone()) {
                open.push(name);
            }
        }
    }
    schema
        .relations
        .retain(|relation| found.contains(&relation.name.to_ascii_lowercase()));
}

/// The table that lists all others, but not itself.
fn own_list() -> Relation {
    let columns = [
        ("type", "text"),
        ("name", "text"),
        ("tbl_name", "text"),
        ("rootpage", "int"),
        ("sql", "text"),
    ];
    let columns = columns
        .iter()
        .zip(1..)
        .map(|((name, kind), number)| Column {
            name: (*name).to_owned(),
            number,
            type_name: (*kind).to_owned(),
            category: SqliteDialect.type_category(kind),
            nullable: true,
            ..Column::default()
        });
    Relation {
        name: "sqlite_schema".into(),
        columns: columns.collect(),
        extension: Some(OWN.into()),
        ..Relation::default()
    }
}

fn schema(answers: &Answers, definitions: bool) -> Schema {
    let objects = &answers.objects;
    let mut columns: HashMap<&str, Vec<crate::Row<'_>>> = HashMap::new();
    for row in answers.columns.iter().flat_map(Rows::iter) {
        columns.entry(row.text(0)).or_default().push(row);
    }
    let kinds: HashMap<&str, (&str, bool)> = answers
        .kinds
        .iter()
        .map(|row| (row.text(0), (row.text(1), row.bool(3))))
        .collect();
    let estimates: HashMap<&str, u64> = answers
        .estimates
        .iter()
        .filter_map(|row| Some((row.text(0), row.parse(1)?)))
        .collect();
    let mut relations = vec![own_list()];
    for row in objects.iter() {
        let (kind, name, sql) = (row.text(0), row.text(1), row.get(3));
        let no_columns = Vec::new();
        let columns = columns.get(name).unwrap_or(&no_columns);
        let mut relation = match kind {
            "table" => table(name, sql.unwrap_or_default(), columns),
            "view" => view(name, sql.unwrap_or_default(), columns),
            _ => continue,
        };
        let table_kind = kinds.get(name).map_or("", |(kind, _)| kind);
        relation.extension = if name.starts_with("sqlite_") {
            Some(OWN.into())
        } else {
            (table_kind == "shadow").then(|| SHADOW.into())
        };
        relation.estimated_rows = estimates.get(name).copied();
        relations.push(relation);
    }
    relations.push(own_table());
    relations.sort_by(|a, b| a.name.cmp(&b.name));
    let place = |relations: &[Relation], name: &str| {
        let mut all = relations.iter();
        all.position(|relation| relation.name.eq_ignore_ascii_case(name))
    };
    for row in objects.iter() {
        let (kind, name, Some(sql)) = (row.text(0), row.text(1), row.get(3)) else {
            continue;
        };
        let Some(ix) = place(&relations, row.text(2)) else {
            continue;
        };
        match kind {
            "index" => {
                let index = index(name, sql, &relations[ix]);
                relations[ix].indexes.push(index);
            }
            "trigger" => relations[ix].triggers.push(Trigger {
                name: name.to_owned(),
                enabled: true,
                definition: sql.to_owned(),
                ..Trigger::default()
            }),
            _ => {}
        }
    }
    settle_keys(&mut relations, &answers.schema);
    for relation in &mut relations {
        relation.indexes.sort_by(|a, b| a.name.cmp(&b.name));
        relation.triggers.sort_by(|a, b| a.name.cmp(&b.name));
    }
    if definitions {
        depend(&mut relations, &answers.schema);
    } else {
        for relation in &mut relations {
            (relation.definition, relation.source) = (None, None);
        }
    }
    Schema {
        name: answers.schema.clone(),
        loaded: true,
        relations,
        ..Schema::default()
    }
}

/// The table with all definitions, which doesn't list itself.
fn own_table() -> Relation {
    let columns = ["type", "name", "tbl_name", "rootpage", "sql"];
    let columns = columns.iter().zip(1..).map(|(name, number)| {
        let type_name = if *name == "rootpage" { "INT" } else { "TEXT" };
        Column {
            name: (*name).into(),
            number,
            type_name: type_name.into(),
            category: SqliteDialect.type_category(type_name),
            nullable: true,
            ..Column::default()
        }
    });
    Relation {
        name: "sqlite_schema".into(),
        columns: columns.collect(),
        extension: Some(OWN.into()),
        ..Relation::default()
    }
}

/// Foreign keys name their table and columns in any case, or leave out the
/// columns if they mean the primary key.
fn settle_keys(relations: &mut [Relation], schema: &str) {
    let known: HashMap<String, (String, Vec<String>, Vec<String>)> = relations
        .iter()
        .map(|relation| {
            let columns = relation.columns.iter().map(|column| column.name.clone());
            let key = relation.primary_key().map(|key| key.columns.clone());
            let entry = (
                relation.name.clone(),
                columns.collect(),
                key.unwrap_or_default(),
            );
            (relation.name.to_ascii_lowercase(), entry)
        })
        .collect();
    for key in relations
        .iter_mut()
        .flat_map(|relation| &mut relation.foreign_keys)
    {
        schema.clone_into(&mut key.references.schema);
        let Some((name, columns, primary)) = known.get(&key.references.name.to_ascii_lowercase())
        else {
            continue;
        };
        key.references.name.clone_from(name);
        if key.referenced_columns.is_empty() && primary.len() == key.columns.len() {
            key.referenced_columns.clone_from(primary);
        }
        for column in &mut key.referenced_columns {
            exact(column, columns);
        }
    }
}

/// Writes a name the way its owner does.
fn exact(name: &mut String, known: &[String]) {
    if let Some(known) = known.iter().find(|known| known.eq_ignore_ascii_case(name)) {
        name.clone_from(known);
    }
}

fn depend(relations: &mut [Relation], schema: &str) {
    let known: HashMap<String, (String, RelationKind)> = relations
        .iter()
        .map(|relation| {
            let entry = (relation.name.clone(), relation.kind);
            (relation.name.to_ascii_lowercase(), entry)
        })
        .collect();
    for relation in relations {
        if relation.kind != RelationKind::View {
            continue;
        }
        let names = names(relation.definition.as_deref().unwrap_or_default());
        let own = relation.name.to_ascii_lowercase();
        let needs = names.iter().filter(|name| **name != own);
        relation.depends_on = needs
            .filter_map(|name| known.get(name))
            .map(|(name, kind)| {
                ObjectRef::new(
                    ObjectKind::Relation(*kind),
                    ObjectName::new(schema, name.clone()),
                )
            })
            .collect();
    }
}

fn columns_of(rows: &[crate::Row<'_>]) -> Vec<Column> {
    rows.iter()
        // Hidden columns of virtual tables are arguments rather than values.
        .filter(|row| row.text(7) != "1")
        .map(|row| {
            let type_name = row.text(3).to_owned();
            Column {
                name: row.text(2).to_owned(),
                number: row.parse::<i16>(1).unwrap_or(-1).wrapping_add(1),
                category: SqliteDialect.type_category(&type_name),
                type_name,
                nullable: !row.bool(4),
                default: row.string(5),
                ..Column::default()
            }
        })
        .collect()
}

fn view(name: &str, sql: &str, columns: &[crate::Row<'_>]) -> Relation {
    let head = HeadText::read(sql);
    Relation {
        name: name.to_owned(),
        kind: RelationKind::View,
        columns: columns_of(columns),
        definition: head.map(|head| sql[head.body..].to_owned()),
        source: Some(sql.to_owned()),
        ..Relation::default()
    }
}

/// Names for constraints that have none, to tell them apart.
#[derive(Default)]
struct Names(BTreeSet<String>);

impl Names {
    fn give(&mut self, given: Option<&String>, usual: String) -> (String, bool) {
        let mut name = given.cloned().unwrap_or_else(|| usual.clone());
        let mut number = 2;
        // SQLite lets two of them have the same name.
        while !self.0.insert(name.to_ascii_lowercase()) {
            name = format!("{usual} {number}");
            number += 1;
        }
        let unnamed = given.is_none_or(|given| *given != name);
        (name, unnamed)
    }
}

/// `a, b` for a list of names.
fn listed(names: &[String]) -> String {
    names.join(", ")
}

pub(super) fn quoted_list(names: &[String]) -> String {
    let names: Vec<_> = names
        .iter()
        .map(|name| SqliteDialect.identifier(name))
        .collect();
    names.join(", ")
}

/// The rowid under another name, which SQLite numbers by itself.
pub(super) fn rowid_alias(text: &TableText) -> Option<&str> {
    if text.without_rowid {
        return None;
    }
    let is_integer = |name: &str| {
        let column = text
            .columns
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(name));
        column.filter(|column| column.type_name.eq_ignore_ascii_case("integer"))
    };
    for column in &text.columns {
        for part in &column.parts {
            if let Rule::PrimaryKey { descending, .. } = part.rule {
                // An old mistake that SQLite has to keep.
                return is_integer(&column.name)
                    .filter(|_| !descending)
                    .map(|column| column.name.as_str());
            }
        }
    }
    text.constraints
        .iter()
        .find_map(|constraint| match &constraint.rule {
            Rule::PrimaryKey { keys, .. } => match keys.as_slice() {
                [key] => is_integer(&unquoted(&key.expression)).map(|column| column.name.as_str()),
                _ => None,
            },
            _ => None,
        })
}

/// A table as its definition describes it.
#[derive(Debug, Clone)]
pub(super) struct Structure {
    pub relation: Relation,
    pub text: TableText,
    /// Where each constraint of the relation stands in the text: behind which
    /// column, if it doesn't stand alone, and its place there.
    pub constraints: Vec<(Option<usize>, usize)>,
    /// The same for its foreign keys.
    pub foreign_keys: Vec<(Option<usize>, usize)>,
}

fn table(name: &str, sql: &str, rows: &[crate::Row<'_>]) -> Relation {
    let columns = columns_of(rows);
    if let Some(module) = module(sql) {
        return Relation {
            name: name.to_owned(),
            columns,
            access_method: Some(module),
            source: Some(sql.to_owned()),
            ..Relation::default()
        };
    }
    let structure = structure(name, sql).filter(|read| {
        // Whatever was misunderstood, better to notice.
        let same = |(a, b): (&Column, &Column)| a.name == b.name;
        read.relation.columns.len() == columns.len()
            && read.relation.columns.iter().zip(&columns).all(same)
    });
    let Some(Structure { mut relation, .. }) = structure else {
        return Relation {
            name: name.to_owned(),
            columns,
            source: Some(sql.to_owned()),
            ..Relation::default()
        };
    };
    for (column, now) in relation.columns.iter_mut().zip(columns) {
        (column.type_name, column.default) = (now.type_name, now.default);
        column.category = now.category;
    }
    relation
}

/// `None` if the text isn't understood in full.
pub(super) fn structure(name: &str, sql: &str) -> Option<Structure> {
    let text = TableText::read(sql)?;
    let columns = text.columns.iter().zip(1..).map(|(column, number)| Column {
        name: column.name.clone(),
        number,
        type_name: column.type_name.clone(),
        category: SqliteDialect.type_category(&column.type_name),
        nullable: true,
        ..Column::default()
    });
    let mut relation = Relation {
        name: name.to_owned(),
        columns: columns.collect(),
        source: Some(sql.to_owned()),
        ..Relation::default()
    };
    let known: Vec<String> = relation
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    if text.without_rowid {
        relation.options.push(WITHOUT_ROWID.into());
    }
    if text.strict {
        relation.options.push(STRICT.into());
    }
    for (column, part) in relation.columns.iter_mut().zip(&text.columns) {
        for constraint in &part.parts {
            match &constraint.rule {
                Rule::Collate(name) => column.collation = Some(name.clone()),
                Rule::NotNull => {
                    column.nullable = false;
                    column.not_null = constraint.name.as_ref().map(|name| NotNull {
                        name: name.clone(),
                        ..NotNull::default()
                    });
                }
                Rule::Default(range) => {
                    let default = &sql[range.clone()];
                    let inner = default
                        .strip_prefix('(')
                        .and_then(|text| text.strip_suffix(')'));
                    column.default = Some(inner.unwrap_or(default).trim().to_owned());
                }
                Rule::Generated { expression, stored } => {
                    let expression = sql[expression.clone()].to_owned();
                    column.generated = match stored {
                        true => Generated::Stored(expression),
                        false => Generated::Virtual(expression),
                    };
                }
                _ => {}
            }
        }
    }
    let (mut constraints, mut foreign_keys) = (Vec::new(), Vec::new());
    let of_columns = text.columns.iter().enumerate().flat_map(|(ix, column)| {
        let name = std::slice::from_ref(&column.name);
        let parts = column.parts.iter().enumerate();
        parts.map(move |(part_ix, part)| (part, name, (Some(ix), part_ix)))
    });
    let of_table = text.constraints.iter().enumerate();
    let of_table = of_table.map(|(ix, part)| (part, &[][..], (None, ix)));
    let mut names = Names::default();
    for (part, own, place) in of_columns.chain(of_table) {
        let before = (relation.constraints.len(), relation.foreign_keys.len());
        add_constraint(&mut relation, sql, part, own, &known, &mut names);
        if relation.constraints.len() > before.0 {
            constraints.push(place);
        }
        if relation.foreign_keys.len() > before.1 {
            foreign_keys.push(place);
        }
        if let Rule::PrimaryKey {
            autoincrement: true,
            ..
        } = part.rule
        {
            let key = relation.primary_key().map(|key| key.columns.clone());
            let columns = relation.columns.iter_mut();
            for column in columns.filter(|c| key.as_ref().is_some_and(|key| key.contains(&c.name)))
            {
                column.generated = Generated::IdentityByDefault;
            }
        }
    }
    if text.without_rowid || text.strict || rowid_alias(&text).is_some() {
        // Only an ordinary table lets a primary key be empty.
        let key = relation
            .primary_key()
            .map(|key| key.columns.clone())
            .unwrap_or_default();
        let columns = relation.columns.iter_mut();
        for column in columns.filter(|column| key.contains(&column.name)) {
            column.nullable = false;
        }
    }
    Some(Structure {
        relation,
        text,
        constraints,
        foreign_keys,
    })
}

fn add_constraint(
    relation: &mut Relation,
    sql: &str,
    part: &ConstraintText,
    own: &[String],
    known: &[String],
    names: &mut Names,
) {
    let conflict = part.conflict.as_ref();
    let conflict = conflict.map_or_else(String::new, |word| {
        format!(" ON CONFLICT {}", word.to_ascii_uppercase())
    });
    let mut key = |kind: ConstraintKind, keys: &[IndexKey]| {
        let columns: Vec<String> = match keys {
            [] => own.to_vec(),
            keys => keys
                .iter()
                .map(|key| {
                    let mut name = unquoted(&key.expression);
                    exact(&mut name, known);
                    name
                })
                .collect(),
        };
        let (word, usual) = match kind {
            ConstraintKind::PrimaryKey => ("PRIMARY KEY", "primary key".to_owned()),
            _ => ("UNIQUE", format!("unique {}", listed(&columns))),
        };
        let definition = match keys {
            [] => format!("{word} ({}){conflict}", quoted_list(&columns)),
            _ => sql[part.body.clone()].to_owned(),
        };
        let (name, unnamed) = names.give(part.name.as_ref(), usual);
        // Such a key has an index, unless it is the rowid.
        let index = Index {
            name: name.clone(),
            method: "btree".into(),
            unique: true,
            primary: kind == ConstraintKind::PrimaryKey,
            valid: true,
            columns: columns.iter().cloned().map(Some).collect(),
            constraint: true,
            keys: match keys {
                [] => own.iter().map(|name| plain_key(name)).collect(),
                keys => keys.to_vec(),
            },
            ..Index::default()
        };
        let constraint = Constraint {
            name,
            unnamed,
            kind,
            columns,
            definition,
            validated: true,
            ..Constraint::default()
        };
        (constraint, index)
    };
    match &part.rule {
        Rule::PrimaryKey { keys, .. } => {
            let (constraint, index) = key(ConstraintKind::PrimaryKey, keys);
            relation.constraints.push(constraint);
            relation.indexes.push(index);
        }
        Rule::Unique { keys } => {
            let (constraint, index) = key(ConstraintKind::Unique, keys);
            relation.constraints.push(constraint);
            relation.indexes.push(index);
        }
        Rule::Check(range) => {
            let (name, unnamed) = names.give(part.name.as_ref(), "check".into());
            relation.constraints.push(Constraint {
                name,
                unnamed,
                kind: ConstraintKind::Check,
                columns: own.to_vec(),
                definition: format!("CHECK ({}){conflict}", &sql[range.clone()]),
                validated: true,
                ..Constraint::default()
            });
        }
        Rule::ForeignKey(key) => {
            let mut columns = match own {
                [] => key.columns.clone(),
                own => own.to_vec(),
            };
            for column in &mut columns {
                exact(column, known);
            }
            let usual = format!("foreign key {}", listed(&columns));
            let (name, unnamed) = names.give(part.name.as_ref(), usual);
            relation.foreign_keys.push(ForeignKey {
                name,
                unnamed,
                definition: foreign_key(&columns, key),
                columns,
                references: ObjectName::new("", key.table.clone()),
                referenced_columns: key.referenced.clone(),
                on_update: key.on_update,
                on_delete: key.on_delete,
                deferrable: key.deferrable,
                initially_deferred: key.initially_deferred,
                validated: true,
                ..ForeignKey::default()
            });
        }
        _ => {}
    }
}

fn plain_key(name: &str) -> IndexKey {
    IndexKey {
        expression: SqliteDialect.identifier(name),
        nulls_first: true,
        ..IndexKey::default()
    }
}

/// `ON DELETE CASCADE`, with a space in front.
pub(super) fn actions(on_update: ForeignKeyAction, on_delete: ForeignKeyAction) -> String {
    let word = |action| match action {
        ForeignKeyAction::NoAction => None,
        ForeignKeyAction::Restrict => Some("RESTRICT"),
        ForeignKeyAction::Cascade => Some("CASCADE"),
        ForeignKeyAction::SetNull => Some("SET NULL"),
        ForeignKeyAction::SetDefault => Some("SET DEFAULT"),
    };
    let mut sql = String::new();
    if let Some(word) = word(on_update) {
        sql.push_str(&format!(" ON UPDATE {word}"));
    }
    if let Some(word) = word(on_delete) {
        sql.push_str(&format!(" ON DELETE {word}"));
    }
    sql
}

fn foreign_key(columns: &[String], key: &ForeignKeyText) -> String {
    let mut sql = format!(
        "FOREIGN KEY ({}) REFERENCES {}",
        quoted_list(columns),
        SqliteDialect.identifier(&key.table)
    );
    if !key.referenced.is_empty() {
        sql.push_str(&format!(" ({})", quoted_list(&key.referenced)));
    }
    sql.push_str(&actions(key.on_update, key.on_delete));
    if key.deferrable {
        sql.push_str(" DEFERRABLE");
        if key.initially_deferred {
            sql.push_str(" INITIALLY DEFERRED");
        }
    }
    sql
}

fn index(name: &str, sql: &str, table: &Relation) -> Index {
    let text = IndexText::read(sql).unwrap_or_default();
    let columns = text.keys.iter().map(|key| {
        let name = unquoted(&key.expression);
        let column = table
            .columns
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(&name));
        column.map(|column| column.name.clone())
    });
    Index {
        name: name.to_owned(),
        method: "btree".into(),
        unique: text.unique,
        valid: true,
        columns: columns.collect(),
        definition: sql.to_owned(),
        predicate: text.predicate.clone().map(|range| sql[range].to_owned()),
        keys: text.keys,
        ..Index::default()
    }
}

/// Reads one table with everything that matters for its rows.
pub(super) async fn describe_table(
    session: &Session,
    name: &ObjectName,
) -> Result<Option<TableDetails>, QueryError> {
    let schema = match name.schema.as_str() {
        "" => "main",
        schema => schema,
    };
    if !schemas(session)
        .await?
        .iter()
        .any(|known| known.eq_ignore_ascii_case(schema))
    {
        return Ok(None);
    }
    let answers = read(session, schema).await?;
    let is_protected = session.server().is_protected;
    // The old name still works.
    let wanted = match name.name.eq_ignore_ascii_case("sqlite_master") {
        true => "sqlite_schema".into(),
        false => name.name.clone(),
    };
    let details = on_other_thread(move || details(&answers, &wanted, is_protected)).await?;
    let Some(mut details) = details else {
        return Ok(None);
    };
    if details.relation.access_method.is_some() {
        details.no_returning = true;
        // Only the module knows whether its rows have a number.
        let table = SqliteDialect.qualified_name(&details.name.schema, &details.name.name);
        let query = format!("select rowid from {table} limit 0");
        if session.fetch(&query).await.is_err() {
            details.address = Some(Vec::new());
        }
    }
    Ok(Some(details))
}

fn details(answers: &Answers, wanted: &str, is_protected: bool) -> Option<TableDetails> {
    let mut schema = schema(answers, true);
    let place = schema
        .relations
        .iter()
        .position(|relation| relation.name.eq_ignore_ascii_case(wanted))?;
    let name = ObjectName::new(schema.name.clone(), schema.relations[place].name.clone());
    let references = schema.relations.iter().flat_map(|relation| {
        let table = ObjectName::new(schema.name.clone(), relation.name.clone());
        let keys = relation.foreign_keys.iter();
        keys.filter(|key| key.references.name == name.name)
            .map(move |key| Reference {
                table: table.clone(),
                key: key.clone(),
            })
    });
    let referenced_by = references.collect();
    let mut relation = schema.relations.swap_remove(place);
    let sql = relation.source.as_deref().unwrap_or_default();
    let text = TableText::read(sql);
    // Without `autoincrement` it counts just the same. Only a table that
    // rows go into has to know.
    let counts = text.as_ref().and_then(rowid_alias).map(str::to_owned);
    if let Some(column) = counts.and_then(|name| {
        let mut columns = relation.columns.iter_mut();
        columns.find(|column| column.name.eq_ignore_ascii_case(&name))
    }) {
        column.generated = Generated::IdentityByDefault;
    }
    let without_rowid = text.as_ref().is_some_and(|text| text.without_rowid);
    let is_own = relation.extension.is_some();
    let may_change = relation.kind == RelationKind::Table && !is_own && !is_protected;
    let is_filled = |name: &String| relation.column(name).is_some_and(|column| !column.nullable);
    let mut keys: Vec<Vec<String>> = Vec::new();
    let unique = relation
        .indexes
        .iter()
        .filter(|index| index.unique && index.predicate.is_none());
    let mut unique: Vec<_> = unique.collect();
    unique.sort_by_key(|index| !index.primary);
    for index in unique {
        let columns: Option<Vec<String>> = index.columns.iter().cloned().collect();
        if let Some(columns) = columns
            && !columns.is_empty()
            && columns.iter().all(is_filled)
        {
            keys.push(columns);
        }
    }
    let is_free = |name: &&str| {
        let mut columns = relation.columns.iter();
        !columns.any(|column| column.name.eq_ignore_ascii_case(name))
    };
    let address = ["rowid", "_rowid_", "oid"].into_iter().find(is_free);
    let has_address = relation.kind == RelationKind::Table && !without_rowid;
    let address = address.filter(|_| has_address).map(str::to_owned);
    let changeable = relation.columns.iter().filter(|column| {
        !matches!(
            column.generated,
            Generated::Stored(_) | Generated::Virtual(_)
        )
    });
    Some(TableDetails {
        may_insert: may_change,
        may_delete: may_change,
        may_update: match may_change {
            true => changeable.map(|column| column.name.clone()).collect(),
            false => BTreeSet::new(),
        },
        address: Some(address.into_iter().collect()),
        name,
        keys,
        referenced_by,
        labels: BTreeMap::new(),
        is_final: false,
        no_returning: false,
        relation,
    })
}

/// SQLite says which column a value is from, though not in the case that the
/// table uses, and it says so of the rowid as well.
pub(super) async fn resolve_columns(
    session: &Session,
    columns: &mut [ColumnInfo],
) -> Result<(), QueryError> {
    let tables: BTreeSet<ObjectName> = columns
        .iter()
        .filter_map(|column| column.source.as_ref()?.table.clone())
        .collect();
    for table in tables {
        let details = describe_table(session, &table).await?;
        for column in columns.iter_mut() {
            let Some(source) = &mut column.source else {
                continue;
            };
            if source.table.as_ref() != Some(&table) {
                continue;
            }
            let name = source.column.clone().unwrap_or_default();
            let found = details.as_ref().and_then(|details| {
                let mut all = details.relation.columns.iter();
                let found = all.find(|other| other.name.eq_ignore_ascii_case(&name))?;
                Some((details.name.clone(), found))
            });
            match found {
                Some((table, found)) => {
                    source.table = Some(table);
                    source.column = Some(found.name.clone());
                    source.column_number = found.number;
                }
                None => column.source = None,
            }
        }
    }
    Ok(())
}
