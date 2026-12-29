//! Finds out what the names of a statement stand for, and what is wrong with
//! them. Wherever something isn't known for certain, it assumes the best.

mod expressions;
mod grouping;
mod mysql;
mod queries;
mod statements;
mod tables;

use std::{cell::Cell, collections::HashSet, ops::Range, rc::Rc};

use super::{Fix, Grammar, Known, Problem, ProblemKind, closest, tree, tree::*};
use crate::{
    catalog::{Catalog, DataTypeKind, Relation, Routine, RoutineKind, Schema},
    dialect::Dialect,
    sql::analysis::Name,
};

/// More aren't worth listing for one statement.
const MAX_PROBLEMS: usize = 100;

pub(super) fn check<'a>(
    sql: &'a str,
    statement: &'a Statement,
    dialect: &'a dyn Dialect,
    grammar: &'a Grammar,
    known: &Known<'a>,
) -> Vec<Problem> {
    let mut binder = Binder {
        sql,
        dialect,
        grammar,
        known: *known,
        problems: Vec::new(),
        seen: Vec::new(),
        links: Vec::new(),
        levels: 0,
    };
    binder.statement(statement, None, None);
    binder.problems
}

/// The columns something gives back.
#[derive(Clone, Default)]
struct Columns<'a> {
    /// `None` for a name that depends on the version of the server.
    names: Rc<[Option<&'a str>]>,
    /// Whether these are all.
    complete: bool,
}

/// A table that can be used in a part of a query.
struct Table<'a> {
    name: Option<&'a str>,
    schema: Option<&'a str>,
    /// Whether it has another name here than in the database.
    renamed: bool,
    columns: Columns<'a>,
    relation: Option<(&'a Schema, &'a Relation)>,
    range: Range<usize>,
    /// At most one row comes from it.
    one_row: bool,
    /// It can look at the tables before it, or makes up its own rows.
    lateral: bool,
}

/// The tables of one query.
#[derive(Clone, Default)]
struct Level<'a> {
    id: usize,
    tables: Vec<Rc<Table<'a>>>,
    /// The columns that need no table before them, with the table's place.
    /// `using` makes one of two.
    plain: Vec<(&'a str, usize)>,
    /// Whether `plain` has all there are.
    complete: bool,
    /// What its result is called, where that can be used as well.
    aliases: Rc<[&'a str]>,
}

/// A query and those around it.
#[derive(Clone, Copy)]
struct Scope<'a, 'e> {
    level: &'e Level<'a>,
    outer: Option<&'e Scope<'a, 'e>>,
    /// Whether the aliases of the level count here, not only in queries inside.
    aliases: bool,
}

struct Ctes<'a, 'e> {
    known: Vec<KnownCte<'a>>,
    outer: Option<&'e Ctes<'a, 'e>>,
}

struct KnownCte<'a> {
    name: &'a str,
    columns: Columns<'a>,
    used: Cell<bool>,
    one_row: bool,
}

/// Which table a column belongs to: the number of its level, and its place.
type Place = (usize, usize);

enum Found<'a> {
    Column(Place, &'a str),
    /// It is fine, but there is nothing more to say about it.
    Fine,
    /// There is a mistake, which was noted.
    Wrong,
}

struct Binder<'a> {
    sql: &'a str,
    dialect: &'a dyn Dialect,
    grammar: &'a Grammar,
    known: Known<'a>,
    problems: Vec<Problem>,
    /// The tables of all columns so far. `None` if it could be any.
    seen: Vec<Option<Place>>,
    /// The tables that a condition of a join brings together, with the number
    /// of their level. `None` if one isn't clear.
    links: Vec<(usize, Option<Vec<usize>>)>,
    levels: usize,
}

type Outer<'a, 'e> = Option<&'e Scope<'a, 'e>>;
type With<'a, 'e> = Option<&'e Ctes<'a, 'e>>;

impl<'a> Binder<'a> {
    fn add(&mut self, kind: ProblemKind, range: Range<usize>, message: String, fixes: Vec<Fix>) {
        if self.problems.len() < MAX_PROBLEMS {
            self.problems.push(Problem {
                kind,
                range,
                message,
                fixes,
            });
        }
    }

    fn quote(&self, name: &str) -> String {
        self.dialect.identifier(name)
    }

    fn level(&mut self) -> Level<'a> {
        self.levels += 1;
        Level {
            id: self.levels,
            complete: true,
            ..Level::default()
        }
    }

    // --- What the catalog knows ---

    /// The catalog, if it has been read at all.
    fn catalog(&self) -> Option<&'a Catalog> {
        let catalog = self.known.catalog?;
        (!catalog.schemas.is_empty()).then_some(catalog)
    }

    /// The schemas a name can be in, or `None` if they aren't all known.
    fn schemas(&self, schema: Option<&Name>) -> Option<Vec<&'a Schema>> {
        let catalog = self.catalog()?;
        let names: Vec<&str> = match schema {
            Some(name) if self.known.touched.has(&name.text) => return None,
            Some(name) => vec![&name.text],
            None if self.known.touched.path(self.known.search_path) => return None,
            None => self.known.search_path?.iter().map(|s| &**s).collect(),
        };
        let mut found = Vec::new();
        for name in names {
            match self.schema(catalog, name) {
                Some(schema) if schema.loaded => found.push(schema),
                Some(_) => return None,
                // A path may name schemas that don't exist.
                None if schema.is_none() && !name.starts_with("pg_") => {}
                None => return None,
            }
        }
        Some(found)
    }

    /// Notes a schema that doesn't exist, and says whether that is so.
    fn schema_is_unknown(&mut self, name: &Name) -> bool {
        let Some(catalog) = self.catalog() else {
            return false;
        };
        if self.schema(catalog, &name.text).is_some()
            || self.known.touched.has(&name.text)
            || name.text.starts_with("pg_")
        {
            return false;
        }
        let names = catalog.schemas.iter().map(|schema| schema.name.as_str());
        let fixes = self.renames(&name.text, name.range.clone(), names);
        let message = format!("There is no schema “{}”.", name.text);
        self.add(
            ProblemKind::UnknownSchema,
            name.range.clone(),
            message,
            fixes,
        );
        true
    }

    fn renames<'b>(
        &self,
        wrong: &str,
        range: Range<usize>,
        names: impl IntoIterator<Item = &'b str>,
    ) -> Vec<Fix> {
        let names = closest(wrong, names).into_iter();
        let fixes = names.map(|name| {
            let name = self.quote(name);
            Fix::replace(format!("Change to {name}"), range.clone(), name)
        });
        fixes.collect()
    }

    // --- Which names are the same ---

    /// For columns and functions.
    fn same(&self, one: &str, other: &str) -> bool {
        one == other || (self.grammar.mysql.is_some() && ignoring_case(one, other))
    }

    /// For tables, schemas, and their aliases.
    fn same_table(&self, one: &str, other: &str) -> bool {
        let ignores_case = |rules: super::MySqlRules| !rules.exact_tables;
        one == other || (self.grammar.mysql.is_some_and(ignores_case) && ignoring_case(one, other))
    }

    fn same_schema(&self, one: &str, other: &str) -> bool {
        let is_virtual = self.grammar.mysql.is_some() && mysql::is_virtual(one);
        self.same_table(one, other) || (is_virtual && ignoring_case(one, other))
    }

    fn schema(&self, catalog: &'a Catalog, name: &str) -> Option<&'a Schema> {
        let found = catalog.schema(name).map(|schema| &**schema);
        found.or_else(|| {
            let mut schemas = catalog.schemas.iter();
            let found = schemas.find(|schema| self.same_schema(&schema.name, name));
            found.map(|schema| &**schema)
        })
    }

    fn relation_in(&self, schema: &'a Schema, name: &str) -> Option<&'a Relation> {
        schema.relation(name).or_else(|| {
            self.grammar.mysql?;
            let ignores_case = mysql::is_virtual(&schema.name);
            schema.relations.iter().find(|relation| {
                self.same_table(&relation.name, name)
                    || (ignores_case && ignoring_case(&relation.name, name))
            })
        })
    }

    /// The name of a column as the table has it.
    fn listed(&self, columns: &Columns<'a>, name: &str) -> Option<&'a str> {
        let mut names = columns.names.iter().flatten();
        names.find(|own| self.same(own, name)).copied()
    }

    fn relation_columns(relation: &'a Relation) -> Columns<'a> {
        let names = relation.columns.iter().map(|c| Some(c.name.as_str()));
        Columns {
            names: names.collect(),
            complete: true,
        }
    }

    /// The columns of a table in the database, and the table if it was found.
    fn relation(&mut self, path: &'a [Name]) -> (Columns<'a>, Option<(&'a Schema, &'a Relation)>) {
        let nothing = (Columns::default(), None);
        let (name, schema) = match path {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return nothing,
        };
        if let Some(schema) = schema
            && self.schema_is_unknown(schema)
        {
            return nothing;
        }
        if self.known.touched.has(&name.text) {
            return nothing;
        }
        let Some(schemas) = self.schemas(schema) else {
            return nothing;
        };
        for schema in &schemas {
            if let Some(relation) = self.relation_in(schema, &name.text) {
                return (Self::relation_columns(relation), Some((schema, relation)));
            }
            // A sequence can be read like a table, and indexes have names too.
            if schema.sequence(&name.text).is_some() {
                return nothing;
            }
        }
        if self.grammar.mysql.is_some() && mysql::may_exist(&name.text, &schemas) {
            return nothing;
        }
        let fixes = self.table_fixes(name, schema, &schemas);
        let message = match schema {
            Some(schema) => format!("There is no table “{}” in {}.", name.text, schema.text),
            None => format!("There is no table “{}”.", name.text),
        };
        self.add(
            ProblemKind::UnknownTable,
            name.range.clone(),
            message,
            fixes,
        );
        nothing
    }

    fn table_fixes(&self, name: &Name, schema: Option<&Name>, schemas: &[&Schema]) -> Vec<Fix> {
        let mut fixes = Vec::new();
        let whole = schema.map_or(name.range.start, |schema| schema.range.start)..name.range.end;
        let elsewhere = self.catalog().into_iter().flat_map(|c| &c.schemas);
        for other in elsewhere.filter(|schema| !schema.system) {
            if other.relation(&name.text).is_some() && fixes.len() < 3 {
                let path = format!("{}.{}", self.quote(&other.name), self.quote(&name.text));
                fixes.push(Fix::replace(
                    format!("Change to {path}"),
                    whole.clone(),
                    path,
                ));
            }
        }
        let names = schemas.iter().filter(|s| !s.system || schema.is_some());
        let names = names.flat_map(|schema| schema.relations.iter().map(|r| r.name.as_str()));
        fixes.extend(self.renames(&name.text, name.range.clone(), names));
        fixes
    }

    fn routines(&self, schemas: &[&'a Schema], name: &str) -> Vec<&'a Routine> {
        let mut found = Vec::new();
        for schema in schemas {
            if self.grammar.mysql.is_some() {
                let same = |routine: &&Routine| ignoring_case(&routine.name, name);
                found.extend(schema.routines.iter().filter(same));
                continue;
            }
            let from = schema.routines.partition_point(|r| r.name.as_str() < name);
            let same = schema.routines[from..].iter();
            found.extend(same.take_while(|routine| routine.name == name));
        }
        found
    }
}

fn count_of(count: usize, what: &str) -> String {
    match count {
        1 => format!("1 {what}"),
        _ => format!("{count} {what}s"),
    }
}

/// `t (a, b)`: the first columns get these names.
fn renamed<'a>(columns: Columns<'a>, names: &'a [Name]) -> Columns<'a> {
    if names.is_empty() {
        return columns;
    }
    let mut all: Vec<Option<&'a str>> = columns.names.to_vec();
    for (ix, name) in names.iter().enumerate() {
        match all.get_mut(ix) {
            Some(column) => *column = Some(&name.text),
            None => all.push(Some(&name.text)),
        }
    }
    Columns {
        names: all.into(),
        complete: columns.complete,
    }
}

/// What the server calls a column without an alias, if that is certain.
fn own_name(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Column(path) => path.last().map(|name| name.text.as_str()),
        ExprKind::Call(call) if !call.special => call.path.last().map(|name| name.text.as_str()),
        ExprKind::Cast(inner) => match inner.kind {
            ExprKind::Column(_) => own_name(inner),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a query can't return more than one row.
fn is_one_row(query: &Query) -> bool {
    if query.one_row {
        return true;
    }
    match &query.body {
        Body::Select(select) => {
            // Without `group by`, an aggregate function makes one row of all.
            // Any function will do: this only keeps a warning away.
            let calls = |expr: &Expr| has_call(expr);
            select.from.is_empty()
                || (select.group.is_empty()
                    && select.output.iter().any(|output| calls(&output.value)))
        }
        Body::Values(rows) => rows.len() < 2,
        Body::Nested(inner) => is_one_row(inner),
        Body::Table(_) | Body::Set(..) => false,
    }
}

fn has_call(expr: &Expr) -> bool {
    matches!(expr.kind, ExprKind::Call(_)) || expr.children().into_iter().any(has_call)
}

/// The parts of a condition that all have to be true.
fn conjuncts<'a>(expr: &'a Expr, parts: &mut Vec<&'a Expr>) {
    match &expr.kind {
        ExprKind::And(inner) => inner.iter().for_each(|part| conjuncts(part, parts)),
        _ => parts.push(expr),
    }
}

fn ignoring_case(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
        || (!(one.is_ascii() && other.is_ascii()) && one.to_lowercase() == other.to_lowercase())
}
