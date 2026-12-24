//! Finds out what the names of a statement stand for, and what is wrong with
//! them. Wherever something isn't known for certain, it assumes the best.

mod mysql;

use std::{cell::Cell, collections::HashSet, ops::Range, rc::Rc};

use super::{Fix, Grammar, Known, Problem, ProblemKind, closest, tree::*};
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

    // --- Statements ---

    fn statement(
        &mut self,
        statement: &'a Statement,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        match statement {
            Statement::Query(query) => self.query(query, outer, with),
            Statement::Insert(insert) => self.with(&insert.with, outer, with, |this, with| {
                this.insert(insert, outer, with)
            }),
            Statement::Update(update) => self.with(&update.with, outer, with, |this, with| {
                if update.condition.is_none() && !update.by_cursor {
                    this.missing_where("UPDATE", "changes", &update.word, update.end);
                }
                let mut level = this.level();
                this.target(&update.target, &mut level);
                for assignment in &update.set {
                    this.assigned(&assignment.columns, &level);
                }
                this.tables(&update.from, &mut level, outer, with);
                let scope = Scope {
                    level: &level,
                    outer,
                    aliases: false,
                };
                for assignment in &update.set {
                    this.expr(&assignment.value, &scope, with);
                }
                this.condition(update.condition.as_ref(), &update.from, 1, &scope, with);
                this.returning(&update.returning, level, outer, with)
            }),
            Statement::Modify(modify) => self.with(&modify.with, outer, with, |this, with| {
                this.modify(modify, outer, with)
            }),
            Statement::Delete(delete) => self.with(&delete.with, outer, with, |this, with| {
                if delete.condition.is_none() && !delete.by_cursor {
                    this.missing_where("DELETE", "removes", &delete.word, delete.end);
                }
                let mut level = this.level();
                this.target(&delete.target, &mut level);
                this.tables(&delete.from, &mut level, outer, with);
                let scope = Scope {
                    level: &level,
                    outer,
                    aliases: false,
                };
                this.condition(delete.condition.as_ref(), &delete.from, 1, &scope, with);
                this.returning(&delete.returning, level, outer, with)
            }),
        }
    }

    fn missing_where(&mut self, what: &str, does: &str, word: &Range<usize>, end: usize) {
        let upper = self.sql[word.clone()].starts_with(char::is_uppercase);
        let text = if upper { " WHERE " } else { " where " };
        let mut fix = Fix::insert("Add a WHERE", end, text);
        fix.cursor = Some(end + text.len());
        self.add(
            ProblemKind::MissingWhere,
            word.clone(),
            format!("This {what} {does} every row of the table."),
            vec![fix],
        );
    }

    fn returning(
        &mut self,
        output: &'a [Output],
        mut level: Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        // The row as it was and as it is now.
        let Some(target) = level.tables.first().cloned() else {
            return Columns::default();
        };
        let rows: &[_] = match self.grammar.mysql {
            Some(_) => &[],
            None => &["old", "new"],
        };
        for name in rows.iter().copied() {
            let row = Table {
                name: Some(name),
                schema: None,
                renamed: true,
                columns: target.columns.clone(),
                relation: target.relation,
                range: target.range.clone(),
                one_row: false,
                lateral: false,
            };
            level.tables.push(Rc::new(row));
        }
        let scope = Scope {
            level: &level,
            outer,
            aliases: false,
        };
        self.outputs(output, &scope, with)
    }

    /// The table that is changed.
    fn target(&mut self, item: &'a Item, level: &mut Level<'a>) {
        let Source::Table(path) = &item.source else {
            return;
        };
        let (columns, relation) = self.relation(path);
        self.push(
            level,
            Table {
                name: item.alias.as_ref().or(path.last()).map(|n| n.text.as_str()),
                schema: path.iter().rev().nth(1).map(|name| name.text.as_str()),
                renamed: item.alias.is_some(),
                columns,
                relation,
                range: item.range.clone(),
                one_row: false,
                lateral: false,
            },
        );
    }

    fn push(&mut self, level: &mut Level<'a>, table: Table<'a>) {
        let place = level.tables.len();
        for column in table.columns.names.iter().copied() {
            match column {
                Some(name) => level.plain.push((name, place)),
                None => level.complete = false,
            }
        }
        level.complete &= table.columns.complete;
        level.tables.push(Rc::new(table));
    }

    /// Columns that get a value have to be in the table.
    fn assigned(&mut self, columns: &'a [Name], level: &Level<'a>) {
        let Some(table) = level.tables.first().cloned() else {
            return;
        };
        let mut before = HashSet::new();
        for column in columns {
            self.column_of(&table, column);
            let name = match self.grammar.mysql {
                Some(_) => column.text.to_lowercase(),
                None => column.text.clone(),
            };
            if !before.insert(name) {
                let message = format!("“{}” is here twice.", column.text);
                self.add(
                    ProblemKind::DuplicateName,
                    column.range.clone(),
                    message,
                    Vec::new(),
                );
            }
        }
    }

    fn insert(
        &mut self,
        insert: &'a Insert,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        let (columns, relation) = self.relation(&insert.table);
        let range = match (insert.table.first(), insert.table.last()) {
            (Some(first), Some(last)) => first.range.start..last.range.end,
            _ => 0..0,
        };
        let path = &insert.table;
        let table = Table {
            name: insert.alias.as_ref().or(path.last()).map(|n| &*n.text),
            schema: path.iter().rev().nth(1).map(|name| name.text.as_str()),
            renamed: insert.alias.is_some(),
            columns,
            relation,
            range,
            one_row: false,
            lateral: false,
        };
        let mut level = self.level();
        self.push(&mut level, table);
        self.assigned(&insert.columns, &level);
        if let Some(rows) = &insert.rows {
            self.insert_count(insert, rows, relation.map(|(_, relation)| relation));
            let given = match (self.grammar.mysql, &rows.body) {
                // A value can use the columns before it.
                (Some(_), Body::Values(values)) => {
                    let scope = Scope {
                        level: &level,
                        outer,
                        aliases: false,
                    };
                    for value in values.iter().flatten() {
                        self.expr(value, &scope, with);
                    }
                    Columns::default()
                }
                _ => self.query(rows, outer, with),
            };
            self.insert_query_count(insert, rows, &given, relation.map(|(_, relation)| relation));
        }
        if let Some(conflict) = &insert.conflict {
            {
                let scope = Scope {
                    level: &level,
                    outer,
                    aliases: false,
                };
                for target in &conflict.target {
                    self.expr(target, &scope, with);
                }
            }
            for assignment in &conflict.set {
                self.assigned(&assignment.columns, &level);
            }
            let row = level.tables.first().map(|table| Table {
                name: Some("excluded"),
                schema: None,
                renamed: true,
                columns: table.columns.clone(),
                relation: table.relation,
                range: table.range.clone(),
                one_row: true,
                lateral: false,
            });
            let mut all = level.clone();
            all.tables.extend(row.map(Rc::new));
            let scope = Scope {
                level: &all,
                outer,
                aliases: false,
            };
            for assignment in &conflict.set {
                self.expr(&assignment.value, &scope, with);
            }
            if let Some(condition) = &conflict.condition {
                self.expr(condition, &scope, with);
            }
        }
        if let Some(duplicate) = &insert.duplicate {
            self.duplicate(duplicate, insert, &level, outer, with);
        }
        self.returning(&insert.returning, level, outer, with)
    }

    /// The number of values against the number of columns.
    fn insert_count(&mut self, insert: &'a Insert, rows: &'a Query, relation: Option<&Relation>) {
        let Body::Values(rows) = &rows.body else {
            return;
        };
        for row in rows {
            if row
                .iter()
                .any(|value| matches!(value.kind, ExprKind::Star(_)))
            {
                continue;
            }
            let (Some(first), Some(last)) = (row.first(), row.last()) else {
                continue;
            };
            let range = first.range.start..last.range.end;
            self.count(insert, row.len(), range, relation);
        }
    }

    fn insert_query_count(
        &mut self,
        insert: &'a Insert,
        rows: &'a Query,
        given: &Columns,
        relation: Option<&Relation>,
    ) {
        if !given.complete || matches!(rows.body, Body::Values(_)) {
            return;
        }
        self.count(insert, given.names.len(), rows.range.clone(), relation);
    }

    fn count(
        &mut self,
        insert: &Insert,
        given: usize,
        range: Range<usize>,
        relation: Option<&Relation>,
    ) {
        let message = match (insert.columns.len(), relation) {
            (0, Some(relation)) if self.grammar.mysql.is_some() => {
                let all = relation.columns.len();
                if given == all || relation.columns.iter().any(mysql::is_invisible) {
                    return;
                }
                let has = count_of(all, "column");
                let are = if given == 1 { "is" } else { "are" };
                let given = count_of(given, "value");
                format!("The table has {has}, but there {are} {given}.")
            }
            // Without names, columns at the end may be missing.
            (0, Some(relation)) if given > relation.columns.len() => {
                let has = count_of(relation.columns.len(), "column");
                let given = count_of(given, "value");
                format!("The table has only {has}, but there are {given}.")
            }
            (0, _) => return,
            (wanted, _) if wanted != given => {
                format!(
                    "{} for {}.",
                    count_of(given, "value"),
                    count_of(wanted, "column")
                )
            }
            _ => return,
        };
        self.add(ProblemKind::ValueCount, range, message, Vec::new());
    }

    // --- Queries ---

    /// Binds the `with` queries, then what follows them.
    fn with<T>(
        &mut self,
        with: &'a super::tree::With,
        outer: Outer<'a, '_>,
        around: With<'a, '_>,
        inner: impl FnOnce(&mut Self, With<'a, '_>) -> T,
    ) -> T {
        if with.ctes.is_empty() {
            return inner(self, around);
        }
        let mut ctes = Ctes {
            known: Vec::new(),
            outer: around,
        };
        if with.recursive {
            // Each can use all the others.
            let unknown = with.ctes.iter().map(|cte| KnownCte {
                name: &cte.name.text,
                columns: Columns::default(),
                used: Cell::new(false),
                one_row: false,
            });
            ctes.known = unknown.collect();
        }
        for (ix, cte) in with.ctes.iter().enumerate() {
            let before = ctes.known.get(ix).map(|known| known.used.get());
            let mut columns = self.statement(&cte.body, outer, Some(&ctes));
            if !cte.columns.is_empty() {
                self.too_many_names(&cte.columns, &columns);
                columns = renamed(columns, &cte.columns);
            }
            let known = KnownCte {
                name: &cte.name.text,
                columns,
                // Using itself doesn't count.
                used: Cell::new(before.unwrap_or(false)),
                one_row: matches!(&cte.body, Statement::Query(query) if is_one_row(query)),
            };
            match ctes.known.get_mut(ix) {
                Some(place) => *place = known,
                None => ctes.known.push(known),
            }
            if with.ctes[..ix]
                .iter()
                .any(|other| self.same_table(&other.name.text, &cte.name.text))
            {
                let message = format!("There is already a query “{}”.", cte.name.text);
                let range = cte.name.range.clone();
                self.add(ProblemKind::DuplicateName, range, message, Vec::new());
            }
        }
        let result = inner(self, Some(&ctes));
        for (ix, cte) in with.ctes.iter().enumerate() {
            if ctes.known[ix].used.get() || !matches!(cte.body, Statement::Query(_)) {
                continue;
            }
            let message = format!("Nothing uses “{}”.", cte.name.text);
            let fix = self.without_cte(with, ix);
            self.add(
                ProblemKind::UnusedCte,
                cte.name.range.clone(),
                message,
                fix.into_iter().collect(),
            );
        }
        result
    }

    fn without_cte(&self, with: &super::tree::With, ix: usize) -> Option<Fix> {
        let cte = &with.ctes[ix];
        let range = match (with.ctes.get(ix + 1), ix.checked_sub(1)) {
            (Some(next), _) => cte.range.start..next.range.start,
            (None, Some(before)) => with.ctes[before].range.end..cte.range.end,
            // The whole `with` goes.
            (None, None) => {
                let before = self.sql[..cte.range.start].to_ascii_lowercase();
                let start = before.rfind("with")?;
                let rest = &self.sql[cte.range.end..];
                let space = rest.len() - rest.trim_start().len();
                start..cte.range.end + space
            }
        };
        Some(Fix::replace("Remove it".into(), range, ""))
    }

    fn too_many_names(&mut self, names: &[Name], columns: &Columns) {
        if !columns.complete || names.len() <= columns.names.len() {
            return;
        }
        let extra = &names[columns.names.len()];
        let message = {
            let count = count_of(columns.names.len(), "column");
            format!("There are only {count} to name.")
        };
        self.add(
            ProblemKind::ValueCount,
            extra.range.clone(),
            message,
            Vec::new(),
        );
    }

    fn query(&mut self, query: &'a Query, outer: Outer<'a, '_>, with: With<'a, '_>) -> Columns<'a> {
        self.with(&query.with, outer, with, |this, with| {
            let columns = this.body(query, outer, with);
            let nothing = Level {
                complete: true,
                ..Level::default()
            };
            let scope = Scope {
                level: &nothing,
                outer,
                aliases: false,
            };
            for limit in &query.limit {
                this.expr(limit, &scope, with);
            }
            columns
        })
    }

    fn body(&mut self, query: &'a Query, outer: Outer<'a, '_>, with: With<'a, '_>) -> Columns<'a> {
        match &query.body {
            Body::Select(select) => self.select(select, &query.order, outer, with),
            Body::Nested(inner) => self.query(inner, outer, with),
            Body::Table(path) => {
                let mut level = self.level();
                let from = self.table(path, None, &[], with, path_range(path));
                self.push(&mut level, from);
                level
                    .tables
                    .first()
                    .map(|t| t.columns.clone())
                    .unwrap_or_default()
            }
            Body::Values(rows) => {
                let nothing = Level {
                    complete: true,
                    ..Level::default()
                };
                let scope = Scope {
                    level: &nothing,
                    outer,
                    aliases: false,
                };
                for value in rows.iter().flatten() {
                    self.expr(value, &scope, with);
                }
                let count = rows.first().map_or(0, Vec::len);
                let odd = rows.iter().find(|row| row.len() != count);
                if let Some((first, last)) = odd.and_then(|row| Some((row.first()?, row.last()?))) {
                    let range = first.range.start..last.range.end;
                    // Against the columns of an `insert`, it was noted already.
                    let is_known = self.problems.iter().any(|known| known.range == range);
                    if is_known {
                        return Columns::default();
                    }
                    self.add(
                        ProblemKind::ValueCount,
                        range,
                        "This row has another number of values than the first one.".into(),
                        Vec::new(),
                    );
                    return Columns::default();
                }
                Columns {
                    // `column1` and so on
                    names: vec![None; count].into(),
                    complete: true,
                }
            }
            Body::Set(left, right) => {
                let first = self.query(left, outer, with);
                let second = self.query(right, outer, with);
                if first.complete && second.complete && first.names.len() != second.names.len() {
                    let message = format!(
                        "This part has {}, but the one before it has {}.",
                        count_of(second.names.len(), "column"),
                        first.names.len()
                    );
                    self.add(
                        ProblemKind::ValueCount,
                        right.range.clone(),
                        message,
                        Vec::new(),
                    );
                }
                for order in &query.order {
                    self.order_of_set(order, &first);
                }
                first
            }
        }
    }

    /// Behind a `union`, only the names of its columns work.
    fn order_of_set(&mut self, order: &'a Expr, columns: &Columns<'a>) {
        let ExprKind::Column(path) = &order.kind else {
            return;
        };
        let [name] = path.as_slice() else {
            return;
        };
        let known = columns.complete && columns.names.iter().all(Option::is_some);
        if known && self.listed(columns, &name.text).is_none() {
            let names = columns.names.iter().flatten().copied();
            let fixes = self.renames(&name.text, name.range.clone(), names);
            let message = format!("The result has no column “{}”.", name.text);
            self.add(
                ProblemKind::UnknownColumn,
                name.range.clone(),
                message,
                fixes,
            );
        }
    }

    fn select(
        &mut self,
        select: &'a Select,
        order: &'a [Expr],
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        if self.grammar.mysql.is_some() {
            return self.my_select(select, order, outer, with);
        }
        let mut level = self.level();
        self.tables(&select.from, &mut level, outer, with);
        let scope = Scope {
            level: &level,
            outer,
            aliases: false,
        };
        let columns = self.outputs(&select.output, &scope, with);
        self.condition(select.condition.as_ref(), &select.from, 0, &scope, with);
        let is_output = |expr: &Expr| {
            let ExprKind::Column(path) = &expr.kind else {
                return false;
            };
            let [name] = path.as_slice() else {
                return false;
            };
            columns.names.contains(&Some(&*name.text))
        };
        for expr in &select.distinct_on {
            if !is_output(expr) {
                self.expr(expr, &scope, with);
            }
        }
        for expr in &select.group {
            // The columns of the tables go before those of the result.
            let is_input = match &expr.kind {
                ExprKind::Column(path) => path
                    .first()
                    .is_some_and(|name| level.plain.iter().any(|(own, _)| *own == name.text)),
                _ => false,
            };
            if is_input || !is_output(expr) {
                self.expr(expr, &scope, with);
            }
        }
        for expr in select.having.iter().chain(&select.windows) {
            self.expr(expr, &scope, with);
        }
        for expr in order {
            if !is_output(expr) {
                self.expr(expr, &scope, with);
            }
        }
        self.grouping(select, order, &scope);
        columns
    }

    fn outputs(
        &mut self,
        output: &'a [Output],
        scope: &Scope<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        let mut names = Vec::new();
        let mut complete = true;
        for column in output {
            if let ExprKind::Star(path) = &column.value.kind {
                complete &= self.star(path, scope, &mut names);
                continue;
            }
            self.expr(&column.value, scope, with);
            let alias = column.alias.as_ref().map(|name| name.text.as_str());
            names.push(alias.or_else(|| own_name(&column.value)));
        }
        Columns {
            names: names.into(),
            complete,
        }
    }

    /// `*` or `t.*`. Returns whether all of its columns are known.
    fn star(
        &mut self,
        path: &'a [Name],
        scope: &Scope<'a, '_>,
        names: &mut Vec<Option<&'a str>>,
    ) -> bool {
        let Some((name, before)) = path.split_last() else {
            names.extend(scope.level.plain.iter().map(|(name, _)| Some(*name)));
            return scope.level.complete;
        };
        // `(row).*` has more than one row's columns.
        match self.named(name, before.last(), scope) {
            Some((_, table)) => {
                names.extend(table.columns.names.iter().copied());
                table.columns.complete
            }
            None => {
                self.unknown_alias(name, before.last(), scope);
                false
            }
        }
    }

    // --- Tables ---

    fn tables(
        &mut self,
        from: &'a [From],
        level: &mut Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) {
        for from in from {
            self.from(from, level, outer, with);
        }
        self.duplicates(level);
    }

    fn duplicates(&mut self, level: &Level<'a>) {
        for (ix, table) in level.tables.iter().enumerate() {
            let same = |other: &&Rc<Table>| {
                if self.grammar.mysql.is_some() {
                    return self.is_same_place(other, table);
                }
                // Tables of two schemas may have the same name.
                other.name == table.name
                    && (other.renamed || table.renamed || other.schema == table.schema)
            };
            if table.name.is_some() && level.tables[..ix].iter().any(|other| same(&other)) {
                let name = table.name.unwrap_or_default();
                let message = format!("There are two tables called “{name}”. Give one an alias.");
                let range = table.range.clone();
                self.add(ProblemKind::DuplicateName, range, message, Vec::new());
            }
        }
    }

    fn from(
        &mut self,
        from: &'a From,
        level: &mut Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) {
        let join = match from {
            From::Item(item) => {
                let table = self.item(item, level, outer, with);
                self.push(level, table);
                return;
            }
            From::Join(join) => join,
        };
        // Only the columns of its own tables can be merged. The others can
        // still be used by functions in here, as if they were further out.
        let before = Level {
            id: level.id,
            tables: level.tables.clone(),
            plain: std::mem::take(&mut level.plain),
            complete: std::mem::replace(&mut level.complete, true),
            aliases: Rc::default(),
        };
        let around = Scope {
            level: &before,
            outer,
            aliases: false,
        };
        let outer = Some(&around);
        let first = level.tables.len();
        self.from(&join.left, level, outer, with);
        let middle = (level.tables.len(), level.plain.len());
        let left_complete = level.complete;
        level.complete = true;
        self.from(&join.right, level, outer, with);
        let right_complete = level.complete;
        level.complete = left_complete && right_complete;
        match &join.condition {
            Condition::Cross | Condition::Missing => {}
            Condition::Natural => {
                let (left, right) = level.plain.split_at(middle.1);
                let same: Vec<&str> = left
                    .iter()
                    .map(|(name, _)| *name)
                    .filter(|name| right.iter().any(|(other, _)| self.same(other, name)))
                    .collect();
                if level.complete {
                    self.merge(&mut level.plain, middle.1, &same);
                } else {
                    // Any of them may be one or two.
                    level.plain.clear();
                }
            }
            Condition::Using(names) => {
                for name in names {
                    let (left, right) = level.plain.split_at(middle.1);
                    let has = |side: &[(&str, usize)]| {
                        side.iter().any(|(own, _)| self.same(own, &name.text))
                    };
                    let side = if !has(left) && left_complete {
                        "left"
                    } else if !has(right) && right_complete {
                        "right"
                    } else {
                        continue;
                    };
                    let names: Vec<&str> = match side {
                        "left" => left.iter().map(|(name, _)| *name).collect(),
                        _ => right.iter().map(|(name, _)| *name).collect(),
                    };
                    let fixes = self.renames(&name.text, name.range.clone(), names);
                    let message = format!(
                        "There is no column “{}” on the {side} side of this join.",
                        name.text
                    );
                    self.add(
                        ProblemKind::UnknownColumn,
                        name.range.clone(),
                        message,
                        fixes,
                    );
                }
                let names: Vec<&str> = names.iter().map(|name| name.text.as_str()).collect();
                self.merge(&mut level.plain, middle.1, &names);
            }
            Condition::On(condition) => {
                // Only the tables of this join can be used, but others get a
                // place, so that the numbers stay the same.
                let scope = Scope {
                    level,
                    outer,
                    aliases: false,
                };
                let seen = self.seen.len();
                self.expr(condition, &scope, with);
                let used = self.seen[seen..].iter().map(|place| Some((*place)?.1));
                self.links.push((level.id, used.collect()));
                self.join_condition(condition, seen, level, first..middle.0);
            }
        }
        level.complete &= before.complete;
        let own = std::mem::replace(&mut level.plain, before.plain);
        level.plain.extend(own);
    }

    /// Makes one column of two, for `using` and `natural`.
    fn merge(&self, plain: &mut Vec<(&str, usize)>, middle: usize, names: &[&str]) {
        let mut ix = 0;
        plain.retain(|(name, _)| {
            ix += 1;
            ix <= middle || !names.iter().any(|other| self.same(other, name))
        });
    }

    /// A join whose condition compares a table with itself is a mistake.
    fn join_condition(
        &mut self,
        condition: &Expr,
        seen: usize,
        level: &Level<'a>,
        left: Range<usize>,
    ) {
        let ExprKind::Binary(operator, sides) = &condition.kind else {
            return;
        };
        let is_column = |expr: &Expr| matches!(expr.kind, ExprKind::Column(_));
        if operator != "=" || !is_column(&sides.0) || !is_column(&sides.1) {
            return;
        }
        let [Some(one), Some(other)] = &self.seen[seen..] else {
            return;
        };
        if one != other || one.0 != level.id {
            return;
        }
        let right = left.end..level.tables.len();
        let missing = match left.contains(&one.1) {
            true if right.len() == 1 => right.start,
            false if left.len() == 1 => left.start,
            _ => return,
        };
        let name = level.tables[missing].name.unwrap_or("the other table");
        let message = format!("This compares a table with itself, not with {name}.");
        self.add(
            ProblemKind::JoinCondition,
            condition.range.clone(),
            message,
            Vec::new(),
        );
    }

    fn item(
        &mut self,
        item: &'a Item,
        level: &Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Table<'a> {
        let alias = item.alias.as_ref();
        let inside = Scope {
            level,
            outer,
            aliases: false,
        };
        match &item.source {
            Source::Table(path) => self.table(path, alias, &item.columns, with, item.range.clone()),
            Source::Query(statement) => {
                let outer = if item.lateral { Some(&inside) } else { outer };
                let columns = self.statement(statement, outer, with);
                self.too_many_names(&item.columns, &columns);
                Table {
                    name: alias.map(|name| name.text.as_str()),
                    schema: None,
                    renamed: true,
                    columns: renamed(columns, &item.columns),
                    relation: None,
                    range: item.range.clone(),
                    one_row: matches!(statement, Statement::Query(query) if is_one_row(query)),
                    lateral: item.lateral,
                }
            }
            Source::Functions {
                calls,
                ordinality,
                defined,
            } => {
                let mut all: Vec<Option<&'a str>> = Vec::new();
                let mut complete = true;
                for call in calls {
                    self.expr(call, &inside, with);
                    let ExprKind::Call(call) = &call.kind else {
                        continue;
                    };
                    // A single column gets the name of the table.
                    let only = calls.len() == 1;
                    let name = alias.filter(|_| only).or(call.path.last());
                    match self.function_columns(&call.path, name) {
                        Some(names) => all.extend(names),
                        None => complete = false,
                    }
                }
                if *defined {
                    all = item.columns.iter().map(|c| Some(&*c.text)).collect();
                    complete = true;
                }
                if *ordinality {
                    all.push(Some("ordinality"));
                }
                let columns = Columns {
                    names: all.into(),
                    complete,
                };
                let own = match calls.as_slice() {
                    [
                        Expr {
                            kind: ExprKind::Call(call),
                            ..
                        },
                    ] => call.path.last(),
                    _ => None,
                };
                Table {
                    name: alias.or(own).map(|name| name.text.as_str()),
                    schema: None,
                    renamed: true,
                    columns: renamed(columns, &item.columns),
                    relation: None,
                    range: item.range.clone(),
                    one_row: false,
                    lateral: true,
                }
            }
        }
    }

    /// The columns of a function, if there is no doubt about which it is.
    fn function_columns(
        &self,
        path: &'a [Name],
        name: Option<&'a Name>,
    ) -> Option<Vec<Option<&'a str>>> {
        let (own, schema) = match path {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return None,
        };
        if self.known.touched.has(&own.text) {
            return None;
        }
        let schemas = self.schemas(schema)?;
        let routines = self.routines(&schemas, &own.text);
        let catalog = self.catalog()?;
        // `unnest(a, b)` has two.
        if own.text == "unnest" || routines.is_empty() {
            return None;
        }
        let is_plain = |routine: &&Routine| {
            let Some(returns) = routine.returns.as_deref() else {
                return false;
            };
            let returns = returns.strip_prefix("SETOF ").unwrap_or(returns);
            let returns = returns.trim_end_matches("[]");
            // A row of a table has more columns.
            let is_row = catalog.schemas.iter().any(|schema| {
                schema.relation(returns).is_some()
                    || schema
                        .data_type(returns)
                        .is_some_and(|t| t.kind == DataTypeKind::Composite)
            });
            let has_out = ["OUT ", "INOUT ", "TABLE("];
            !is_row
                && !returns.contains(['.', '('])
                && !["record", "any", "anyelement", "trigger"].contains(&returns)
                && !returns.starts_with("any")
                && !has_out.iter().any(|word| routine.arguments.contains(word))
        };
        routines
            .iter()
            .all(is_plain)
            .then(|| vec![name.map(|name| name.text.as_str())])
    }

    /// A CTE or a table of the database.
    fn table(
        &mut self,
        path: &'a [Name],
        alias: Option<&'a Name>,
        names: &'a [Name],
        with: With<'a, '_>,
        range: Range<usize>,
    ) -> Table<'a> {
        let own = path.last();
        let mut table = Table {
            name: alias.or(own).map(|name| name.text.as_str()),
            schema: path.iter().rev().nth(1).map(|name| name.text.as_str()),
            renamed: alias.is_some(),
            columns: Columns::default(),
            relation: None,
            range,
            one_row: false,
            lateral: false,
        };
        if let [name] = path {
            let mut around = with;
            while let Some(ctes) = around {
                if let Some(cte) = {
                    let mut known = ctes.known.iter().rev();
                    known.find(|cte| self.same_table(cte.name, &name.text))
                } {
                    cte.used.set(true);
                    table.columns = renamed(cte.columns.clone(), names);
                    table.one_row = cte.one_row;
                    table.renamed = true;
                    return table;
                }
                around = ctes.outer;
            }
        }
        // Only the message about a missing table knows of the queries.
        let before = self.problems.len();
        let (columns, relation) = self.relation(path);
        if let (Some(name), Some(problem)) = (own, self.problems.get(before))
            && problem.kind == ProblemKind::UnknownTable
            && path.len() == 1
        {
            let mut ctes = Vec::new();
            let mut around = with;
            while let Some(with) = around {
                ctes.extend(with.known.iter().map(|cte| cte.name));
                around = with.outer;
            }
            let mut fixes = self.renames(&name.text, name.range.clone(), ctes);
            let problem = &mut self.problems[before];
            fixes.append(&mut problem.fixes);
            fixes.truncate(4);
            problem.fixes = fixes;
        }
        table.columns = renamed(columns, names);
        table.relation = relation;
        table
    }

    // --- Expressions ---

    fn expr(&mut self, expr: &'a Expr, scope: &Scope<'a, '_>, with: With<'a, '_>) {
        match &expr.kind {
            ExprKind::Null | ExprKind::Constant | ExprKind::Number(_) => {}
            ExprKind::Column(path) => {
                let place = match self.column(path, scope) {
                    Found::Column(place, _) => Some(place),
                    Found::Fine | Found::Wrong => None,
                };
                self.seen.push(place);
            }
            ExprKind::Star(path) => {
                self.star(path, scope, &mut Vec::new());
                self.seen.push(None);
            }
            ExprKind::Query(statement) | ExprKind::Exists(statement) => {
                self.statement(statement, Some(scope), with);
            }
            ExprKind::Binary(operator, sides) => {
                self.null_comparison(operator, expr, &sides.0, &sides.1);
                self.expr(&sides.0, scope, with);
                self.expr(&sides.1, scope, with);
            }
            ExprKind::Call(call) => {
                self.function(call, scope);
                for part in expr.children() {
                    self.expr(part, scope, with);
                }
            }
            ExprKind::And(_) | ExprKind::Cast(_) | ExprKind::Other(_) => {
                for part in expr.children() {
                    self.expr(part, scope, with);
                }
            }
        }
    }

    fn null_comparison(&mut self, operator: &str, expr: &Expr, left: &Expr, right: &Expr) {
        let is_null = |expr: &Expr| matches!(expr.kind, ExprKind::Null);
        let word = match operator {
            "=" => "is null",
            "<>" | "!=" => "is not null",
            _ => return,
        };
        let value = match (is_null(left), is_null(right)) {
            (false, true) => left,
            (true, false) => right,
            _ => return,
        };
        let null = if is_null(left) { left } else { right };
        let upper = self.sql[null.range.clone()].contains("NULL");
        let word = if upper {
            word.to_uppercase()
        } else {
            word.to_owned()
        };
        let text = format!("{} {word}", &self.sql[value.range.clone()]);
        let title = format!("Change to {}", word.to_uppercase());
        self.add(
            ProblemKind::NullComparison,
            expr.range.clone(),
            "Nothing equals NULL, so this is never true.".into(),
            vec![Fix::replace(title, expr.range.clone(), text)],
        );
    }

    fn function(&mut self, call: &'a Call, scope: &Scope<'a, '_>) {
        let (name, schema) = match call.path.as_slice() {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return,
        };
        if let Some(rules) = self.grammar.mysql {
            return self.my_function(call, name, schema, rules);
        }
        if call.special
            || self.known.touched.has(&name.text)
            || schema.is_some_and(|schema| self.schema_is_unknown(schema))
        {
            return;
        }
        let Some(schemas) = self.schemas(schema) else {
            return;
        };
        // A type works like a function that converts to it.
        if !self.routines(&schemas, &name.text).is_empty()
            || schemas.iter().any(|schema| {
                schema.data_type(&name.text).is_some() || schema.relation(&name.text).is_some()
            })
        {
            return;
        }
        // `name(t)` means `t.name`.
        if let [argument] = call.arguments.as_slice()
            && matches!(argument.kind, ExprKind::Column(_) | ExprKind::Other(_))
        {
            let mut around = Some(scope);
            while let Some(scope) = around {
                let level = scope.level;
                if !level.complete || level.plain.iter().any(|(own, _)| *own == name.text) {
                    return;
                }
                around = scope.outer;
            }
        }
        let catalog = self.catalog();
        let elsewhere = catalog.into_iter().flat_map(|catalog| &catalog.schemas);
        let mut fixes: Vec<Fix> = Vec::new();
        for other in elsewhere.filter(|schema| !schema.system) {
            if schema.is_none() && !self.routines(&[other], &name.text).is_empty() {
                let path = format!("{}.{}", self.quote(&other.name), self.quote(&name.text));
                fixes.push(Fix::replace(
                    format!("Change to {path}"),
                    name.range.clone(),
                    path,
                ));
            }
        }
        fixes.truncate(3);
        let names = schemas.iter().flat_map(|schema| &schema.routines);
        let names = names
            .filter(|routine| !routine.name.starts_with('_'))
            .map(|routine| routine.name.as_str())
            .chain(self.grammar.special_functions.iter().copied());
        fixes.extend(self.renames(&name.text, name.range.clone(), names));
        let message = format!("There is no function “{}”.", name.text);
        self.add(
            ProblemKind::UnknownFunction,
            name.range.clone(),
            message,
            fixes,
        );
    }

    /// The closest table with this name.
    fn named<'e>(
        &self,
        name: &Name,
        schema: Option<&Name>,
        scope: &Scope<'a, 'e>,
    ) -> Option<(Place, Rc<Table<'a>>)> {
        let mut around = Some(scope);
        while let Some(scope) = around {
            let found = scope.level.tables.iter().position(|table| {
                table
                    .name
                    .is_some_and(|own| self.same_table(own, &name.text))
                    && schema.is_none_or(|schema| {
                        // On MySQL, an alias is in the schema of its table.
                        self.grammar.mysql.is_some() && table.renamed
                            || !table.renamed
                                && table
                                    .schema
                                    .is_none_or(|own| self.same_schema(own, &schema.text))
                    })
            });
            if let Some(place) = found {
                return Some(((scope.level.id, place), scope.level.tables[place].clone()));
            }
            around = scope.outer;
        }
        None
    }

    fn unknown_alias(&mut self, name: &Name, schema: Option<&Name>, scope: &Scope<'a, '_>) {
        let mut tables: Vec<Rc<Table<'a>>> = Vec::new();
        let mut around = Some(scope);
        while let Some(scope) = around {
            tables.extend(scope.level.tables.iter().cloned());
            around = scope.outer;
        }
        // The table is there, but has an alias.
        let hidden = tables.iter().find(|table| {
            table.renamed
                && table
                    .relation
                    .is_some_and(|(_, own)| self.same_table(&own.name, &name.text))
        });
        let range = schema.map_or(name.range.start, |schema| schema.range.start)..name.range.end;
        if let Some(alias) = hidden.and_then(|table| table.name) {
            let message = format!("“{}” is called “{alias}” here.", name.text);
            let quoted = self.quote(alias);
            let fix = Fix::replace(format!("Change to {quoted}"), range.clone(), quoted);
            self.add(ProblemKind::UnknownAlias, range, message, vec![fix]);
            return;
        }
        let names = tables.iter().filter_map(|table| table.name);
        let fixes = self.renames(&name.text, range.clone(), names);
        let message = format!("There is no table “{}” here.", name.text);
        self.add(ProblemKind::UnknownAlias, range, message, fixes);
    }

    /// Whether every table has a column like this, although it isn't listed,
    /// or a function that works like one.
    fn is_hidden(&self, name: &str) -> bool {
        if self.grammar.mysql.is_some() {
            let mut hidden = self.grammar.hidden_columns.iter();
            return hidden.any(|own| own.eq_ignore_ascii_case(name));
        }
        let is_function = || {
            let schemas = self.catalog().into_iter().flat_map(|c| &c.schemas);
            { schemas }.any(|schema| {
                !self.routines(&[schema], name).is_empty() || schema.data_type(name).is_some()
            })
        };
        self.grammar.hidden_columns.contains(&name) || is_function()
    }

    fn column_of(&mut self, table: &Rc<Table<'a>>, name: &Name) -> bool {
        let names = &table.columns.names;
        let known = table.columns.complete && names.iter().all(Option::is_some);
        if !known || self.listed(&table.columns, &name.text).is_some() {
            return true;
        }
        let fixes = self.renames(
            &name.text,
            name.range.clone(),
            names.iter().flatten().copied(),
        );
        let message = match table.name {
            Some(table) => format!("“{table}” has no column “{}”.", name.text),
            None => format!("There is no column “{}”.", name.text),
        };
        self.add(
            ProblemKind::UnknownColumn,
            name.range.clone(),
            message,
            fixes,
        );
        false
    }

    fn column(&mut self, path: &'a [Name], scope: &Scope<'a, '_>) -> Found<'a> {
        let (name, table, schema) = match path {
            [name] => return self.plain_column(name, scope),
            [table, name] => (name, table, None),
            [schema, table, name] => (name, table, Some(schema)),
            _ => return Found::Fine,
        };
        let Some((place, found)) = self.named(table, schema, scope) else {
            self.unknown_alias(table, schema, scope);
            return Found::Wrong;
        };
        if let Some(own) = self.listed(&found.columns, &name.text) {
            return Found::Column(place, own);
        }
        if self.is_hidden(&name.text) || self.column_of(&found, name) {
            return Found::Column(place, &name.text);
        }
        Found::Wrong
    }

    fn plain_column(&mut self, name: &'a Name, scope: &Scope<'a, '_>) -> Found<'a> {
        let mut around = Some(scope);
        let mut unsure = false;
        let mut is_inside = false;
        while let Some(scope) = around {
            let level = scope.level;
            if (scope.aliases || is_inside)
                && level.aliases.iter().any(|own| self.same(own, &name.text))
            {
                return Found::Fine;
            }
            is_inside = true;
            let mut places = { level.plain.iter() }.filter(|(own, _)| self.same(own, &name.text));
            if let Some((own, place)) = places.next() {
                let others: Vec<usize> = places.map(|(_, place)| *place).collect();
                if others.is_empty() {
                    return match unsure || !level.complete {
                        // Another table may have one, too.
                        true => Found::Fine,
                        false => Found::Column((level.id, *place), own),
                    };
                }
                self.ambiguous(name, level, *place, &others);
                return Found::Wrong;
            }
            if !level.complete {
                unsure = true;
                break;
            }
            around = scope.outer;
        }
        let is_mysql = self.grammar.mysql.is_some();
        if unsure
            || self.grammar.hidden_columns.contains(&&*name.text)
            || (is_mysql && self.is_hidden(&name.text))
        {
            return Found::Fine;
        }
        // A whole row
        if !is_mysql && let Some((place, _)) = self.named(name, None, scope) {
            return Found::Column(place, "");
        }
        let mut names: Vec<&str> = Vec::new();
        let mut tables = 0;
        let mut around = Some(scope);
        while let Some(scope) = around {
            tables += scope.level.tables.len();
            names.extend(scope.level.plain.iter().map(|(name, _)| *name));
            around = scope.outer;
        }
        let fixes = self.renames(&name.text, name.range.clone(), names);
        // Here, double quotes are for texts already.
        let may_be_text = name.quoted && !is_mysql;
        let message = match (tables, may_be_text) {
            // `= "text"`
            (_, true) if fixes.is_empty() => format!(
                "There is no column “{}”. Text goes in single quotes.",
                name.text
            ),
            (0, _) => format!(
                "There is no column “{}”: no table is named here.",
                name.text
            ),
            _ => format!("There is no column “{}”.", name.text),
        };
        let mut fixes = fixes;
        if may_be_text && fixes.is_empty() {
            let text = self.dialect.quote_literal(&name.text);
            fixes.push(Fix::replace(
                format!("Change to {text}"),
                name.range.clone(),
                text,
            ));
        }
        self.add(
            ProblemKind::UnknownColumn,
            name.range.clone(),
            message,
            fixes,
        );
        Found::Wrong
    }

    fn ambiguous(&mut self, name: &Name, level: &Level<'a>, first: usize, others: &[usize]) {
        let places = std::iter::once(&first).chain(others);
        let tables: Vec<&str> = places.filter_map(|p| level.tables[*p].name).collect();
        let fixes = tables.iter().map(|table| {
            let path = format!("{}.{}", self.quote(table), self.quote(&name.text));
            Fix::replace(format!("Change to {path}"), name.range.clone(), path)
        });
        let fixes = fixes.collect();
        let message = format!("“{}” is in {}.", name.text, tables.join(" and "));
        self.add(
            ProblemKind::AmbiguousColumn,
            name.range.clone(),
            message,
            fixes,
        );
    }

    // --- Conditions ---

    /// `where`, and whether it connects all the tables before it. `target` is
    /// how many tables come before those of `from`.
    fn condition(
        &mut self,
        condition: Option<&'a Expr>,
        from: &'a [From],
        target: usize,
        scope: &Scope<'a, '_>,
        with: With<'a, '_>,
    ) {
        let mut parts = Vec::new();
        if let Some(condition) = condition {
            conjuncts(condition, &mut parts);
        }
        // Which tables belong together: those of a join do.
        let mut groups: Vec<Range<usize>> = (0..target).map(|ix| ix..ix + 1).collect();
        let mut end = target;
        for from in from {
            end = add_groups(from, end, &mut groups);
        }
        let mut leader: Vec<usize> = (0..groups.len()).collect();
        // Functions and `lateral` queries may use any table before them.
        for (ix, group) in groups.iter().enumerate() {
            let tables = scope.level.tables.get(group.clone()).unwrap_or_default();
            if tables.iter().any(|table| table.lateral) {
                leader[..=ix].fill(0);
            }
        }
        let mut settled = vec![false; groups.len()];
        let mut unsure = false;
        for (_, link) in self.links.extract_if(.., |(id, _)| *id == scope.level.id) {
            let Some(link) = link else {
                unsure = true;
                continue;
            };
            let mut used = link
                .iter()
                .filter_map(|place| groups.iter().position(|group| group.contains(place)));
            if let Some(first) = used.next() {
                used.for_each(|other| unite(&mut leader, first, other));
            }
        }
        for part in parts {
            let seen = self.seen.len();
            self.expr(part, scope, with);
            let mut used: Vec<usize> = Vec::new();
            for place in self.seen.split_off(seen) {
                match place {
                    Some((id, place)) if id == scope.level.id => {
                        used.extend(groups.iter().position(|group| group.contains(&place)));
                    }
                    Some(_) => {}
                    None => unsure = true,
                }
            }
            used.sort_unstable();
            used.dedup();
            match used.as_slice() {
                // `a.id = 1` picks a row by itself.
                [one] => settled[*one] |= picks(part),
                [first, rest @ ..] => {
                    for other in rest {
                        unite(&mut leader, *first, *other);
                    }
                }
                [] => {}
            }
        }
        if groups.len() < 2 || unsure {
            return;
        }
        let tables = &scope.level.tables;
        let counts = |ix: &usize| {
            let group = &groups[*ix];
            let all = tables.get(group.clone()).unwrap_or_default();
            // Without its columns, nobody can tell what it is.
            !settled[*ix]
                && !all.is_empty()
                && all
                    .iter()
                    .all(|table| !table.one_row && !table.lateral && table.columns.complete)
        };
        let mut real = (0..groups.len()).filter(counts);
        let Some(first) = real.next() else {
            return;
        };
        let Some(apart) = real.find(|ix| leader[*ix] != leader[first]) else {
            return;
        };
        let name = |ix: usize| {
            let table = &tables[groups[ix].start];
            table.name.unwrap_or("a query").to_owned()
        };
        let message = format!(
            "No condition connects {} with {}, so every row is combined with every other.",
            name(apart),
            name(first)
        );
        let range = tables[groups[apart].start].range.clone();
        self.add(ProblemKind::CartesianProduct, range, message, Vec::new());
    }

    // --- Grouping ---

    fn grouping(&mut self, select: &'a Select, order: &'a [Expr], scope: &Scope<'a, '_>) {
        if select.grouping_sets || !self.wants_grouping() {
            return;
        }
        let outputs = || select.output.iter().map(|output| &output.value);
        // MySQL doesn't sort a single row.
        let sorts = self.grammar.mysql.is_none() || !select.group.is_empty();
        let order = if sorts { order } else { &[] };
        let all = || {
            outputs()
                .chain(&select.having)
                .chain(order)
                .chain(&select.windows)
        };
        let mut has_aggregate = false;
        for expr in all() {
            match self.aggregates(expr) {
                Some(has) => has_aggregate |= has,
                None => return,
            }
        }
        // MySQL also takes `having` for a second `where`.
        let is_having = select.having.is_some() && self.grammar.mysql.is_none();
        if !has_aggregate && select.group.is_empty() && !is_having {
            return;
        }
        // What is in `group by`, with numbers and aliases looked up.
        let mut keys: Vec<&'a Expr> = Vec::new();
        for expr in &select.group {
            let expr = match &expr.kind {
                ExprKind::Number(number) => {
                    match number.checked_sub(1).and_then(|ix| select.output.get(ix)) {
                        Some(output) => &output.value,
                        None => return,
                    }
                }
                ExprKind::Column(path) if path.len() == 1 => {
                    let name = &path[0].text;
                    let is_input =
                        { scope.level.plain.iter() }.any(|(own, _)| self.same(own, name));
                    let mut outputs = select.output.iter();
                    let alias = outputs.find(|output| {
                        output
                            .alias
                            .as_ref()
                            .is_some_and(|alias| self.same(&alias.text, name))
                    });
                    match alias {
                        Some(output) if !is_input => &output.value,
                        _ => expr,
                    }
                }
                _ => expr,
            };
            keys.push(expr);
        }
        let mut columns: Vec<(Place, &'a str)> = Vec::new();
        let mut inside: Vec<(Place, &'a str)> = Vec::new();
        for key in &keys {
            if let ExprKind::Column(path) = &key.kind {
                match self.quiet_column(path, scope) {
                    // By a whole row
                    Some((_, "")) | None => return,
                    Some(column) => columns.push(column),
                }
            } else {
                let before = inside.len();
                if !self.columns_in(key, scope, &mut inside) {
                    return;
                }
                // `+1` can stand for a column as well.
                if self.grammar.mysql.is_some() && inside.len() == before {
                    return;
                }
            }
        }
        let mut missing: Vec<(&'a Expr, (Place, &'a str))> = Vec::new();
        let has_mysql = self.grammar.mysql.is_some();
        let is_alias = |expr: &Expr| {
            let ExprKind::Column(path) = &expr.kind else {
                return false;
            };
            let [name] = path.as_slice() else {
                return false;
            };
            let mut outputs = select.output.iter();
            outputs.any(|output| {
                let own = output.alias.as_ref().map(|alias| &*alias.text);
                let own = own.or_else(|| own_name(&output.value));
                own == Some(&*name.text)
                    || (has_mysql && own.is_some_and(|own| ignoring_case(own, &name.text)))
            })
        };
        for expr in outputs().chain(&select.having).chain(&select.windows) {
            if !self.ungrouped(expr, scope, &mut missing) {
                return;
            }
        }
        for expr in order.iter().filter(|expr| !is_alias(expr)) {
            if !self.ungrouped(expr, scope, &mut missing) {
                return;
            }
        }
        if self.grammar.mysql.is_some() {
            columns.append(&mut inside);
            self.my_ungrouped(select, scope, &columns, &mut missing);
        }
        let level = scope.level;
        missing.retain(|(_, (place, name))| {
            // An expression in `group by` may be this one written differently.
            let grouped = columns.contains(&(*place, name)) || inside.contains(&(*place, name));
            if place.0 != level.id || grouped {
                return false;
            }
            let table = &level.tables[place.1];
            // `using` makes one column of two.
            let merged = columns.iter().any(|(other, own)| {
                own == name
                    && *other != *place
                    && level.plain.iter().filter(|(plain, _)| plain == own).count() == 1
            });
            // The primary key decides about all the others.
            let by_key = table
                .relation
                .and_then(|(_, relation)| relation.primary_key());
            let by_key = by_key.is_some_and(|key| {
                { &key.columns }.iter().all(|key| {
                    columns
                        .iter()
                        .any(|(other, own)| other == place && own == key)
                })
            });
            !merged && !by_key
        });
        let mut said = HashSet::new();
        for (expr, column) in missing {
            if !said.insert(column) {
                continue;
            }
            let text = &self.sql[expr.range.clone()];
            let fix = match select.group_end {
                Some(end) => {
                    Fix::insert(format!("Add {text} to GROUP BY"), end, format!(", {text}"))
                }
                None => {
                    // All that are missing at once, because one alone doesn't help.
                    let mut names: Vec<&str> = Vec::new();
                    for output in outputs() {
                        if let ExprKind::Column(_) = output.kind {
                            names.push(&self.sql[output.range.clone()]);
                        }
                    }
                    if !names.contains(&text) {
                        names.push(text);
                    }
                    names.dedup();
                    let names = names.join(", ");
                    let text = format!(" group by {names}");
                    Fix::insert(format!("Add GROUP BY {names}"), select.condition_end, text)
                }
            };
            let message =
                format!("{text} has to be in GROUP BY or inside of an aggregate function.");
            self.add(
                ProblemKind::Grouping,
                expr.range.clone(),
                message,
                vec![fix],
            );
        }
    }

    /// Whether an expression uses an aggregate function. `None` if that isn't
    /// certain.
    fn aggregates(&self, expr: &Expr) -> Option<bool> {
        let mut found = false;
        if let ExprKind::Call(call) = &expr.kind {
            found = !call.over && self.is_aggregate(call)?;
        }
        for part in expr.children() {
            found |= self.aggregates(part)?;
        }
        Some(found)
    }

    fn is_aggregate(&self, call: &Call) -> Option<bool> {
        if call.special {
            return Some(false);
        }
        let (name, schema) = match call.path.as_slice() {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return None,
        };
        if self.known.touched.has(&name.text) {
            return None;
        }
        if let Some(rules) = self.grammar.mysql {
            return self.my_is_aggregate(name, schema, rules);
        }
        let schemas = self.schemas(schema)?;
        let routines = self.routines(&schemas, &name.text);
        let count = routines
            .iter()
            .filter(|routine| routine.kind == RoutineKind::Aggregate)
            .count();
        match count {
            0 if !routines.is_empty() => Some(false),
            count if count == routines.len() && count > 0 => Some(true),
            _ => None,
        }
    }

    /// What a column is, without noting any problem.
    fn quiet_column(
        &mut self,
        path: &'a [Name],
        scope: &Scope<'a, '_>,
    ) -> Option<(Place, &'a str)> {
        let before = self.problems.len();
        let found = self.column(path, scope);
        self.problems.truncate(before);
        match found {
            Found::Column(place, name) => Some((place, name)),
            Found::Fine | Found::Wrong => None,
        }
    }

    /// Collects the columns of an expression. Returns false if one is unknown.
    fn columns_in(
        &mut self,
        expr: &'a Expr,
        scope: &Scope<'a, '_>,
        found: &mut Vec<(Place, &'a str)>,
    ) -> bool {
        match &expr.kind {
            ExprKind::Column(path) => match self.quiet_column(path, scope) {
                Some(column) => found.push(column),
                None => return false,
            },
            ExprKind::Star(_) | ExprKind::Query(_) | ExprKind::Exists(_) => return false,
            _ => {}
        }
        expr.children()
            .into_iter()
            .all(|part| self.columns_in(part, scope, found))
    }

    /// Collects columns outside of aggregate functions. Returns false if
    /// something can't be judged.
    fn ungrouped(
        &mut self,
        expr: &'a Expr,
        scope: &Scope<'a, '_>,
        found: &mut Vec<(&'a Expr, (Place, &'a str))>,
    ) -> bool {
        match &expr.kind {
            ExprKind::Column(path) => {
                match self.quiet_column(path, scope) {
                    Some((_, "")) | None => return false,
                    Some(column) => found.push((expr, column)),
                }
                true
            }
            ExprKind::Star(_) => false,
            // `grouping(a)` and the like
            ExprKind::Call(call) if call.special && call.path[0].text == "grouping" => false,
            ExprKind::Call(call) if !call.over && self.is_aggregate(call) == Some(true) => true,
            _ => expr
                .children()
                .into_iter()
                .all(|part| self.ungrouped(part, scope, found)),
        }
    }
}

fn count_of(count: usize, what: &str) -> String {
    match count {
        1 => format!("1 {what}"),
        _ => format!("{count} {what}s"),
    }
}

fn path_range(path: &[Name]) -> Range<usize> {
    match (path.first(), path.last()) {
        (Some(first), Some(last)) => first.range.start..last.range.end,
        _ => 0..0,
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

/// Whether a condition may choose a single row.
fn picks(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Binary(operator, _) => operator == "=",
        // `in (…)` and the like
        ExprKind::Other(_) => true,
        _ => false,
    }
}

fn count_items(from: &From) -> usize {
    match from {
        From::Item(_) => 1,
        From::Join(join) => count_items(&join.left) + count_items(&join.right),
    }
}

/// The tables that belong together because they are joined, from `start` on.
/// Returns where they end.
fn add_groups(from: &From, start: usize, groups: &mut Vec<Range<usize>>) -> usize {
    if let From::Join(join) = from
        && matches!(join.condition, Condition::Missing)
    {
        let middle = add_groups(&join.left, start, groups);
        return add_groups(&join.right, middle, groups);
    }
    let end = start + count_items(from);
    groups.push(start..end);
    end
}

/// Makes one group of two.
fn unite(leader: &mut [usize], one: usize, other: usize) {
    let (from, to) = (leader[other], leader[one]);
    for leader in leader {
        if *leader == from {
            *leader = to;
        }
    }
}

fn ignoring_case(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
        || (!(one.is_ascii() && other.is_ascii()) && one.to_lowercase() == other.to_lowercase())
}
