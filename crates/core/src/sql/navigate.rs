//! What the name at the cursor is: where it is declared, what the database
//! knows about it, where else it is used, and what has to change to rename it.

#[cfg(test)]
mod tests;

use std::{collections::HashSet, ops::Range};

use super::{
    analysis::{
        Analysis, Clause, Name, OutputColumn, OutputValue, ReferenceKind, Resolver, ScopeId,
        Source, SourceKind, Table, analyze, matches_path, unquote,
    },
    params::parameters,
};
use crate::{
    catalog::{Catalog, ObjectKind, ObjectName, ObjectRef, Relation},
    dialect::{Dialect, Statement, TokenKind, tokens},
};

/// Queries that use queries that use queries … stop here.
const MAX_DEPTH: usize = 16;
/// Columns that a description lists.
const MAX_COLUMNS: usize = 30;

/// A text and all that is needed to understand its names.
#[derive(Clone, Copy)]
pub struct Script<'a> {
    pub sql: &'a str,
    pub statements: &'a [Statement],
    pub dialect: &'a dyn Dialect,
    pub catalog: &'a Catalog,
    pub search_path: &'a [String],
}

/// What a name stands for. Equal symbols are the same thing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Symbol {
    /// An alias, a `with` query, or a column of one, by the place where it is
    /// declared.
    Local(usize),
    Parameter(String),
    Object(ObjectRef),
    /// Something the catalog doesn't know, by the text of its name.
    Unknown(ReferenceKind, String),
}

/// A name in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub range: Range<usize>,
    pub symbol: Symbol,
    /// Whether the name is given here.
    pub declares: bool,
}

/// What to show about a name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Description {
    /// The name in the text.
    pub range: Range<usize>,
    /// In a few words, such as `table public.otters`.
    pub title: String,
    /// SQL that defines it.
    pub code: String,
    pub comment: Option<String>,
}

/// Where a name is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// In the same text.
    Place(Range<usize>),
    Object(ObjectRef),
}

/// One change of the text, as [`Script::actions`] offers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub title: String,
    pub edits: Vec<(Range<usize>, String)>,
}

impl Script<'_> {
    /// The names of one statement, in the order of the text.
    fn names(&self, statement: &Statement) -> Vec<Found> {
        let analysis = analyze(self.sql, statement.body.clone(), self.dialect);
        let names = Names {
            script: self,
            resolver: Resolver {
                analysis: &analysis,
                catalog: self.catalog,
                search_path: self.search_path,
            },
            found: Vec::new(),
        };
        let mut found = names.collect();
        if let Some(created) = created(self.sql, statement, self.dialect) {
            // The same name can be found as a table already.
            found.retain(|other| other.range != created.range);
            let path = created.path.as_slice();
            let known = match created.kind {
                ReferenceKind::Table => self.relation(path),
                _ => self.routine(path),
            };
            let symbol = known.map(Symbol::Object);
            found.push(Found {
                range: created.range,
                symbol: symbol.unwrap_or_else(|| unknown(created.kind, path)),
                declares: true,
            });
        }
        found.sort_by_key(|found| (found.range.start, !found.declares));
        found.dedup_by(|next, first| next.range == first.range);
        found
    }

    fn resolver<'a>(&'a self, analysis: &'a Analysis) -> Resolver<'a> {
        Resolver {
            analysis,
            catalog: self.catalog,
            search_path: self.search_path,
        }
    }

    /// Enough to look for a name that stands alone.
    fn no_query(&self) -> Analysis {
        Analysis {
            ignores_case: self.dialect.ignores_case(),
            ..Analysis::default()
        }
    }

    fn relation(&self, path: &[Name]) -> Option<ObjectRef> {
        let analysis = self.no_query();
        let (schema, relation) = self.resolver(&analysis).relation(path)?;
        let name = ObjectName::new(schema.name.clone(), relation.name.clone());
        Some(ObjectRef::new(ObjectKind::Relation(relation.kind), name))
    }

    /// Without its arguments, as calls don't tell which of several it is.
    fn routine(&self, path: &[Name]) -> Option<ObjectRef> {
        let analysis = self.no_query();
        let routines = self.resolver(&analysis).routines(path);
        let (schema, routine) = routines.first()?;
        let name = ObjectName::new(schema.name.clone(), routine.name.clone());
        Some(ObjectRef::new(ObjectKind::Routine(routine.kind), name))
    }

    /// Whether it is a part of a value, as in `(row).field`.
    fn is_field(&self, at: usize) -> bool {
        self.sql[..at].trim_end().ends_with('.')
    }

    fn statement_at(&self, offset: usize) -> Option<&Statement> {
        let mut statements = self.statements.iter();
        statements.find(|one| one.range.start <= offset && offset <= one.end)
    }

    /// The name at an offset or directly before it.
    pub fn name_at(&self, offset: usize) -> Option<Found> {
        for parameter in self.parameters() {
            for range in parameter.ranges {
                if range.contains(&offset) || range.end == offset {
                    return Some(Found {
                        range,
                        symbol: Symbol::Parameter(parameter.name),
                        declares: false,
                    });
                }
            }
        }
        let names = self.names(self.statement_at(offset)?);
        let inside = names.iter().find(|name| name.range.contains(&offset));
        let found = inside.or_else(|| names.iter().find(|name| name.range.end == offset));
        found.cloned()
    }

    fn parameters(&self) -> Vec<super::params::Parameter> {
        // Reading everything again is only worth it if there can be one.
        match self.sql.contains([':', '$']) {
            true => parameters(self.sql, self.dialect),
            false => Vec::new(),
        }
    }

    /// Every place with the same meaning as the name at an offset, in the
    /// order of the text. Things of one statement are only looked for there.
    pub fn uses(&self, offset: usize) -> Vec<Found> {
        let Some(name) = self.name_at(offset) else {
            return Vec::new();
        };
        let names = match &name.symbol {
            Symbol::Parameter(wanted) => {
                let mut all = self.parameters().into_iter();
                let ranges = all.find(|one| one.name == *wanted).map(|one| one.ranges);
                let found = ranges.into_iter().flatten().map(|range| Found {
                    range,
                    symbol: name.symbol.clone(),
                    declares: false,
                });
                return found.collect();
            }
            Symbol::Local(_) => self
                .statement_at(offset)
                .map(|statement| self.names(statement))
                .unwrap_or_default(),
            _ => self.names_like(&self.sql[name.range.clone()]),
        };
        let same = names
            .into_iter()
            .filter(|other| other.symbol == name.symbol);
        same.collect()
    }

    /// The names of all statements that have this one somewhere.
    pub(crate) fn names_like(&self, name: &str) -> Vec<Found> {
        let name = name.trim_matches(['"', '`']).to_ascii_lowercase();
        let mut names = Vec::new();
        for statement in self.statements {
            let text = self.sql[statement.body.clone()].to_ascii_lowercase();
            if text.contains(&name) {
                names.extend(self.names(statement));
            }
        }
        names
    }

    /// Where the name at an offset is declared.
    pub fn definition(&self, offset: usize) -> Option<(Range<usize>, Target)> {
        let name = self.name_at(offset)?;
        let target = match &name.symbol {
            Symbol::Local(_) | Symbol::Unknown(..) => Target::Place(self.declared(&name, offset)?),
            Symbol::Parameter(_) => Target::Place(self.uses(offset).first()?.range.clone()),
            Symbol::Object(object) => match self.declared(&name, offset) {
                // The script makes it, which says more than what is there now.
                Some(place) if !name.declares => Target::Place(place),
                _ => Target::Object(self.first_of(object)),
            },
        };
        Some((name.range, target))
    }

    /// Calls don't tell which of several functions they mean.
    fn first_of(&self, object: &ObjectRef) -> ObjectRef {
        let name = &object.name;
        let schema = self.catalog.schema(&name.schema);
        let mut routines = schema.iter().flat_map(|schema| &schema.routines);
        match { &mut routines }.find(|routine| routine.name == name.name) {
            Some(routine) if matches!(object.kind, ObjectKind::Routine(_)) => {
                object.clone().with_detail(routine.signature.clone())
            }
            _ => object.clone(),
        }
    }

    /// The place in the text that declares it.
    fn declared(&self, name: &Found, offset: usize) -> Option<Range<usize>> {
        let uses = self.uses(offset);
        let mut places = uses.into_iter().filter(|other| other.declares);
        let first = places.next()?;
        // The last one before the name, if it is made several times.
        let last = places.take_while(|place| place.range.start <= name.range.start);
        Some(last.last().unwrap_or(first).range)
    }

    /// Describes the name at an offset. `None` if there is nothing to say.
    pub fn describe(&self, offset: usize) -> Option<Description> {
        let name = self.name_at(offset)?;
        let mut description = match &name.symbol {
            Symbol::Object(object) => self.describe_object(object)?,
            Symbol::Local(_) => self.describe_local(&name, offset)?,
            Symbol::Parameter(parameter) => Description {
                title: format!("parameter {parameter}"),
                ..Description::default()
            },
            Symbol::Unknown(..) => {
                let place = self.declared(&name, offset)?;
                let statement = self.statement_at(place.start)?;
                Description {
                    title: "made by this script".into(),
                    code: shorten(&self.sql[statement.body.clone()]),
                    ..Description::default()
                }
            }
        };
        description.range = name.range;
        Some(description)
    }

    fn describe_object(&self, object: &ObjectRef) -> Option<Description> {
        let schema = self.catalog.schema(&object.name.schema);
        let title = format!("{} {}", object.kind.label(), object.name);
        match object.kind {
            ObjectKind::Schema => {
                let schema = schema?;
                Some(Description {
                    title: format!("schema {}", schema.name),
                    comment: schema.comment.clone(),
                    ..Description::default()
                })
            }
            ObjectKind::Column => {
                let relation = schema?.relation(&object.name.name)?;
                let column = object.detail.as_deref()?;
                Some(self.describe_column(relation, &object.name, column))
            }
            ObjectKind::Routine(_) => {
                let named = |routine: &&crate::catalog::Routine| routine.name == object.name.name;
                let routines: Vec<_> = schema?.routines.iter().filter(named).collect();
                let lines = routines.iter().take(8).map(|routine| {
                    let returns = routine.returns.as_deref();
                    let returns = returns.map(|of| format!(" returns {of}"));
                    let returns = returns.unwrap_or_default();
                    format!("{}({}){returns}", routine.name, routine.arguments)
                });
                let mut lines: Vec<_> = lines.collect();
                if routines.len() > lines.len() {
                    lines.push(format!("-- and {} more", routines.len() - lines.len()));
                }
                Some(Description {
                    title,
                    code: lines.join("\n"),
                    comment: routines.iter().find_map(|routine| routine.comment.clone()),
                    ..Description::default()
                })
            }
            _ => {
                let relation = schema?.relation(&object.name.name)?;
                Some(Description {
                    title,
                    code: columns_of(relation),
                    comment: relation.comment.clone(),
                    ..Description::default()
                })
            }
        }
    }

    fn describe_column(&self, relation: &Relation, table: &ObjectName, name: &str) -> Description {
        let column = relation.columns.iter().find(|column| column.name == name);
        let mut description = Description {
            title: format!("column of {table}"),
            ..Description::default()
        };
        if let Some(column) = column {
            description.code = format!("{name} {}", column.type_name);
            if !column.nullable {
                description.code.push_str(" not null");
            }
            if let Some(default) = &column.default {
                description.code.push_str(&format!(" default {default}"));
            }
            description.comment.clone_from(&column.comment);
        }
        for key in &relation.foreign_keys {
            if let Some(ix) = key.columns.iter().position(|column| column == name) {
                let other = key.referenced_columns.get(ix);
                let other = other.map(|other| format!(" ({other})")).unwrap_or_default();
                let line = format!("\n    references {}{other}", key.references);
                description.code.push_str(&line);
            }
        }
        description
    }

    fn describe_local(&self, name: &Found, offset: usize) -> Option<Description> {
        let Symbol::Local(at) = name.symbol else {
            return None;
        };
        let statement = self.statement_at(offset)?;
        let analysis = analyze(self.sql, statement.body.clone(), self.dialect);
        let resolver = self.resolver(&analysis);
        for (ix, scope) in analysis.scopes.iter().enumerate() {
            let id = ScopeId(ix);
            let ctes = scope.ctes.iter();
            if let Some(cte) = { ctes }.find(|cte| cte.name.range.start == at) {
                return Some(Description {
                    title: "query of this statement".into(),
                    code: shorten(&self.sql[cte.range.clone()]),
                    ..Description::default()
                });
            }
            let is_it = |name: &Name| name.range.start == at;
            let mut sources = scope.sources.iter();
            let source = sources.find(|source| source.alias.as_ref().is_some_and(is_it));
            if let Some(source) = source {
                let of = match resolver.table(id, source) {
                    Some(Table::Relation(schema, relation)) => {
                        let name = ObjectName::new(schema.name.clone(), relation.name.clone());
                        let kind = ObjectKind::Relation(relation.kind);
                        let table = self.describe_object(&ObjectRef::new(kind, name))?;
                        return Some(Description {
                            title: format!("alias of {}", table.title),
                            ..table
                        });
                    }
                    Some(Table::Cte(_)) => "alias of a query of this statement",
                    Some(Table::Query(_)) => "alias of a subquery",
                    _ => "alias",
                };
                return Some(Description {
                    title: of.into(),
                    code: shorten(&self.sql[source.range.clone()]),
                    ..Description::default()
                });
            }
            let named = |output: &&OutputColumn| output.name.as_ref().is_some_and(is_it);
            if let Some(output) = scope.output.iter().find(named) {
                return Some(Description {
                    title: "column of a query".into(),
                    code: shorten(&self.sql[output.range.clone()]),
                    ..Description::default()
                });
            }
        }
        Some(Description {
            title: "column of a query".into(),
            ..Description::default()
        })
    }

    /// Whether [`Script::rename`] can change this name.
    pub fn is_local(&self, name: &Found) -> bool {
        match &name.symbol {
            Symbol::Local(_) => true,
            Symbol::Parameter(name) => !name.starts_with('$'),
            Symbol::Object(_) | Symbol::Unknown(..) => false,
        }
    }

    /// The changes that give a name of the script another one, or why that
    /// can't be done.
    pub fn rename(&self, offset: usize, new: &str) -> Result<Vec<(Range<usize>, String)>, String> {
        let new = new.trim();
        if new.is_empty() {
            return Err("A name can't be empty.".into());
        }
        let name = self.name_at(offset).ok_or("There is no name here.")?;
        let uses = self.uses(offset);
        if let Symbol::Parameter(old) = &name.symbol {
            let is_name = |c: char| c.is_alphanumeric() || c == '_';
            if !new.chars().all(is_name) || new.starts_with(|c: char| c.is_ascii_digit()) {
                return Err("A parameter can only have letters, digits, and underscores.".into());
            }
            if self.parameters().iter().any(|other| other.name == new) && new != old {
                return Err(format!("There is a parameter “{new}” already."));
            }
            let edits = uses.into_iter().map(|one| {
                let is_braces = self.sql[one.range.clone()].starts_with('$');
                let text = if is_braces {
                    format!("${{{new}}}")
                } else {
                    format!(":{new}")
                };
                (one.range, text)
            });
            return Ok(edits.collect());
        }
        if !self.is_local(&name) {
            return Err("This name belongs to the database.".into());
        }
        let text = match new.starts_with('"') && new.ends_with('"') && new.len() > 2 {
            true => new.to_owned(),
            false => self.dialect.identifier(new),
        };
        let edits: Vec<_> = uses
            .iter()
            .map(|one| (one.range.clone(), text.clone()))
            .collect();
        let statement = self.statement_at(offset).ok_or("There is no name here.")?;
        self.check_rename(statement, &uses, &edits)?;
        Ok(edits)
    }

    /// Makes sure that every name means the same as before.
    fn check_rename(
        &self,
        statement: &Statement,
        uses: &[Found],
        edits: &[(Range<usize>, String)],
    ) -> Result<(), String> {
        let before = self.names(statement);
        let old = |range: &Range<usize>| self.name_text(range);
        let wanted = uses.first().map(|one| old(&one.range));
        // The same name at a place that nobody understood.
        let missed = tokens(&self.sql[statement.body.clone()], self.dialect.lex_rules())
            .filter(|token| matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier))
            .map(|token| {
                let start = statement.body.start;
                token.range.start + start..token.range.end + start
            })
            .find(|range| {
                let known = before.iter().find(|name| name.range == *range);
                let known = known.map(|name| &name.symbol);
                Some(old(range)) == wanted && matches!(known, None | Some(Symbol::Unknown(..)))
            });
        if let Some(range) = missed {
            let line = self.sql[..range.start].matches('\n').count() + 1;
            return Err(format!(
                "It isn't clear whether the same name in line {line} means this one."
            ));
        }
        let shift = |at: usize| {
            let earlier = edits.iter().filter(|(range, _)| range.start < at);
            let change: isize = earlier
                .map(|(range, text)| text.len() as isize - range.len() as isize)
                .sum();
            at.saturating_add_signed(change)
        };
        let sql = apply(self.sql, edits);
        let statements = self.dialect.split(&sql);
        let after = Script {
            sql: &sql,
            statements: &statements,
            ..*self
        };
        let moved = after.statement_at(shift(statement.body.start));
        let mut after = moved.map(|one| after.names(one)).unwrap_or_default();
        let mut expected = before;
        for name in &mut expected {
            name.range = shift(name.range.start)..shift(name.range.end);
            if let Symbol::Local(at) = &mut name.symbol {
                *at = shift(*at);
            }
        }
        // Names nobody knows are compared by their text, which can be the same.
        let sort = |names: &mut Vec<Found>| names.sort_by_key(|name| name.range.start);
        sort(&mut expected);
        sort(&mut after);
        match expected == after {
            true => Ok(()),
            false => Err("Another name in this statement is the same already.".into()),
        }
    }

    fn name_text(&self, range: &Range<usize>) -> String {
        let text = &self.sql[range.clone()];
        match text.starts_with(['"', '`', '[']) {
            true => unquote(text),
            false => self.dialect.fold(text),
        }
    }

    /// Changes that can be useful at an offset although nothing is wrong.
    pub fn actions(&self, offset: usize) -> Vec<Action> {
        let mut actions = Vec::new();
        let Some(statement) = self.statement_at(offset) else {
            return actions;
        };
        let analysis = analyze(self.sql, statement.body.clone(), self.dialect);
        let resolver = self.resolver(&analysis);
        for (ix, scope) in analysis.scopes.iter().enumerate() {
            let id = ScopeId(ix);
            for output in &scope.output {
                let OutputValue::Star(path) = &output.value else {
                    continue;
                };
                let is_here = output.range.start <= offset && offset <= output.range.end;
                if is_here && let Some(columns) = self.expand(&resolver, id, path) {
                    actions.push(Action {
                        title: "Write out all columns".into(),
                        edits: vec![(output.range.clone(), columns)],
                    });
                }
            }
        }
        let is_here = |range: &Range<usize>| range.start <= offset && offset <= range.end;
        let mut qualified = Vec::new();
        for reference in &analysis.references {
            let [name] = reference.path.as_slice() else {
                continue;
            };
            let at = name.range.start;
            if self.is_field(at) {
                continue;
            }
            match reference.kind {
                ReferenceKind::Table if is_here(&reference.range) => {
                    if analysis.cte(reference.scope, &name.text).is_some() {
                        continue;
                    }
                    if let Some((schema, _)) = resolver.relation(&reference.path) {
                        let schema = self.dialect.identifier(&schema.name);
                        actions.push(Action {
                            title: format!("Write the schema “{schema}”"),
                            edits: vec![(at..at, format!("{schema}."))],
                        });
                    }
                }
                ReferenceKind::Column => {
                    let clause = analysis.scope(reference.scope).clause_at(at + 1);
                    // `order by` also takes names of the select list.
                    let is_output = clause.is_some_and(|span| span.clause == Clause::OrderBy)
                        && explicit_output(&analysis, reference.scope, &name.text).is_some();
                    let is_bare = clause.is_some_and(|span| {
                        matches!(span.clause, Clause::Using | Clause::OnConflict)
                    });
                    if is_output || is_bare {
                        continue;
                    }
                    let source = resolver.column(reference.scope, &reference.path);
                    if let Some(table) = source.and_then(|(source, _)| source.name()) {
                        let table = self.dialect.identifier(table);
                        let edit = (at..at, format!("{table}."));
                        if is_here(&reference.range) {
                            actions.push(Action {
                                title: format!("Write the table “{table}”"),
                                edits: vec![edit.clone()],
                            });
                        }
                        qualified.push(edit);
                    }
                }
                _ => {}
            }
        }
        let on_column = actions
            .iter()
            .any(|action| action.title.contains("the table"));
        if on_column && qualified.len() > 1 {
            actions.push(Action {
                title: "Write the table of every column".into(),
                edits: qualified,
            });
        }
        actions
    }

    /// The columns behind `*` or `t.*`.
    fn expand(&self, resolver: &Resolver, id: ScopeId, path: &[Name]) -> Option<String> {
        let scope = resolver.analysis.scope(id);
        // The joined columns come only once then, and first.
        let text = self.sql[scope.range.clone()].to_ascii_lowercase();
        let merges = scope
            .clauses
            .iter()
            .any(|span| span.clause == Clause::Using);
        if merges || text.contains("natural") {
            return None;
        }
        let sources = scope
            .sources
            .iter()
            .filter(|one| matches_path(resolver.analysis, one, path));
        let sources: Vec<_> = sources.collect();
        let qualify = scope.sources.len() > 1 || !path.is_empty();
        let mut names = Vec::new();
        for source in sources {
            let table = self.dialect.identifier(source.name()?);
            for column in resolver.columns(id, source)? {
                let name = self.dialect.identifier(&column.name);
                names.push(match qualify {
                    true => format!("{table}.{name}"),
                    false => name,
                });
            }
        }
        (!names.is_empty()).then(|| names.join(", "))
    }
}

/// The text after all changes, which are in its order and don't overlap.
pub fn apply(sql: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut text = String::with_capacity(sql.len());
    let mut at = 0;
    for (range, new) in edits {
        text.push_str(&sql[at..range.start]);
        text.push_str(new);
        at = range.end;
    }
    text.push_str(&sql[at..]);
    text
}

/// Collects the names of one statement.
struct Names<'a> {
    script: &'a Script<'a>,
    resolver: Resolver<'a>,
    found: Vec<Found>,
}

impl Names<'_> {
    fn collect(mut self) -> Vec<Found> {
        let analysis = self.resolver.analysis;
        for (ix, scope) in analysis.scopes.iter().enumerate() {
            for cte in &scope.ctes {
                self.declare(&cte.name);
                cte.columns.iter().for_each(|name| self.declare(name));
            }
            for source in &scope.sources {
                source.alias.iter().for_each(|name| self.declare(name));
                source.columns.iter().for_each(|name| self.declare(name));
            }
            for output in &scope.output {
                explicit(output)
                    .into_iter()
                    .for_each(|name| self.declare(name));
                if let OutputValue::Star(path) = &output.value {
                    self.table_path(ScopeId(ix), path);
                }
            }
        }
        for reference in &analysis.references {
            let path = reference.path.as_slice();
            let Some((name, before)) = path.split_last() else {
                continue;
            };
            if self.script.is_field(reference.range.start) {
                continue;
            }
            match reference.kind {
                ReferenceKind::Table => {
                    let symbol = self.table(reference.scope, path);
                    self.add(name, symbol);
                    self.schema(before.last());
                }
                ReferenceKind::Function => {
                    let known = self.script.routine(path).map(Symbol::Object);
                    self.add(name, known.unwrap_or_else(|| unknown(reference.kind, path)));
                    self.schema(before.last());
                }
                ReferenceKind::Type => {}
                ReferenceKind::TargetColumn => {
                    let source = analysis.scope(reference.scope).sources.first();
                    let symbol = source.and_then(|source| {
                        self.source_column(reference.scope, source, &name.text, 0)
                    });
                    self.add(
                        name,
                        symbol.unwrap_or_else(|| unknown(reference.kind, path)),
                    );
                }
                ReferenceKind::Column => {
                    let symbol = self.column_use(reference.scope, path);
                    self.add(
                        name,
                        symbol.unwrap_or_else(|| unknown(reference.kind, path)),
                    );
                    self.table_path(reference.scope, before);
                }
            }
        }
        self.found
    }

    fn declare(&mut self, name: &Name) {
        self.found.push(Found {
            range: name.range.clone(),
            symbol: Symbol::Local(name.range.start),
            declares: true,
        });
    }

    fn add(&mut self, name: &Name, symbol: Symbol) {
        self.found.push(Found {
            range: name.range.clone(),
            symbol,
            declares: false,
        });
    }

    fn same(&self, one: &str, other: &str) -> bool {
        self.resolver.analysis.same(one, other)
    }

    fn schema(&mut self, name: Option<&Name>) {
        if let Some(name) = name {
            let object = ObjectRef::schema(name.text.clone());
            self.add(name, Symbol::Object(object));
        }
    }

    /// The name of a table in `from` or anywhere else.
    fn table(&self, scope: ScopeId, path: &[Name]) -> Symbol {
        if let [name] = path
            && let Some(cte) = self.resolver.analysis.cte(scope, &name.text)
        {
            return Symbol::Local(cte.name.range.start);
        }
        if let Some(object) = self.script.relation(path) {
            return Symbol::Object(object);
        }
        // `for update of o`
        let sources = self.resolver.analysis.scope(scope).sources.iter();
        let alias = sources
            .filter_map(|source| source.alias.as_ref())
            .find(|alias| path.len() == 1 && self.same(&alias.text, &path[0].text));
        match alias {
            Some(alias) => Symbol::Local(alias.range.start),
            None => unknown(ReferenceKind::Table, path),
        }
    }

    /// What stands before a column: a table of the query, maybe with a schema.
    fn table_path(&mut self, scope: ScopeId, path: &[Name]) {
        let Some((name, before)) = path.split_last() else {
            return;
        };
        let mut sources = self.resolver.analysis.sources(scope);
        let symbol = sources
            .find(|(_, source)| matches_path(self.resolver.analysis, source, path))
            .and_then(|(id, source)| self.source_name(id, source));
        let symbol = symbol.unwrap_or_else(|| unknown(ReferenceKind::Table, path));
        self.add(name, symbol);
        self.schema(before.last());
    }

    /// What the name of a table in `from` means.
    fn source_name(&self, scope: ScopeId, source: &Source) -> Option<Symbol> {
        if let Some(alias) = &source.alias {
            return Some(Symbol::Local(alias.range.start));
        }
        match &source.kind {
            SourceKind::Table(path) => Some(self.table(scope, path)),
            SourceKind::Function(path) => Some(
                self.script
                    .routine(path)
                    .map_or_else(|| unknown(ReferenceKind::Function, path), Symbol::Object),
            ),
            SourceKind::Subquery(_) => None,
        }
    }

    fn column_use(&self, scope: ScopeId, path: &[Name]) -> Option<Symbol> {
        let analysis = self.resolver.analysis;
        let output = |clauses: &[Clause]| {
            let [name] = path else { return None };
            let clause = analysis.scope(scope).clause_at(name.range.start + 1)?;
            let output = explicit_output(analysis, scope, &name.text)?;
            clauses
                .contains(&clause.clause)
                .then_some(Symbol::Local(output.range.start))
        };
        // `order by` looks at the select list first, `group by` last.
        output(&[Clause::OrderBy])
            .or_else(|| self.column(scope, path, 0))
            .or_else(|| output(&[Clause::GroupBy]))
            .or_else(|| {
                // A whole row.
                let [name] = path else { return None };
                let mut sources = analysis.sources(scope);
                let found = sources
                    .find(|(_, one)| one.name().is_some_and(|own| analysis.same(own, &name.text)));
                found.and_then(|(id, source)| self.source_name(id, source))
            })
    }

    fn column(&self, scope: ScopeId, path: &[Name], depth: usize) -> Option<Symbol> {
        let (name, table) = path.split_last()?;
        let sources = self.resolver.analysis.sources(scope);
        sources
            .filter(|(_, source)| matches_path(self.resolver.analysis, source, table))
            .find_map(|(id, source)| self.source_column(id, source, &name.text, depth + 1))
    }

    /// The column with this name of something in `from`.
    fn source_column(
        &self,
        scope: ScopeId,
        source: &Source,
        name: &str,
        depth: usize,
    ) -> Option<Symbol> {
        if depth > MAX_DEPTH {
            return None;
        }
        let given = |names: &[Name]| {
            let found = names.iter().find(|own| self.same(&own.text, name));
            found.map(|own| Symbol::Local(own.range.start))
        };
        if let Some(own) = given(&source.columns) {
            return Some(own);
        }
        let cte = match &source.kind {
            SourceKind::Subquery(query) => return self.output(*query, name, depth + 1),
            SourceKind::Function(_) => {
                // The only column of a function is called like its alias.
                let columns = self.resolver.columns(scope, source)?;
                let [column] = columns.as_slice() else {
                    return None;
                };
                let alias = source
                    .alias
                    .as_ref()
                    .filter(|_| source.columns.is_empty())?;
                let is_it = self.same(&alias.text, name) && self.same(&column.name, name);
                return is_it.then_some(Symbol::Local(alias.range.start));
            }
            SourceKind::Table(path) => match path.as_slice() {
                [name] => self.resolver.analysis.cte(scope, &name.text),
                _ => None,
            },
        };
        if let Some(cte) = cte {
            let query = || self.output(cte.scope?, name, depth + 1);
            return given(&cte.columns).or_else(query);
        }
        let SourceKind::Table(path) = &source.kind else {
            return None;
        };
        let (schema, relation) = self.resolver.relation(path)?;
        let mut columns = relation.columns.iter();
        let column = columns.find(|column| self.same(&column.name, name))?;
        let table = ObjectName::new(schema.name.clone(), relation.name.clone());
        let column = ObjectRef::new(ObjectKind::Column, table).with_detail(&column.name);
        Some(Symbol::Object(column))
    }

    /// The column with this name that a query gives back.
    fn output(&self, query: ScopeId, name: &str, depth: usize) -> Option<Symbol> {
        if depth > MAX_DEPTH {
            return None;
        }
        let scope = self.resolver.analysis.scope(query);
        scope.output.iter().find_map(|output| {
            if let OutputValue::Star(path) = &output.value {
                let mut sources = scope.sources.iter();
                return { &mut sources }
                    .filter(|source| matches_path(self.resolver.analysis, source, path))
                    .find_map(|source| self.source_column(query, source, name, depth + 1));
            }
            let own = output.name.as_ref();
            let own = own.filter(|own| self.same(&own.text, name))?;
            match (&output.value, explicit(output)) {
                (_, Some(own)) => Some(Symbol::Local(own.range.start)),
                (OutputValue::Column(path), None) => self.column(query, path, depth + 1),
                _ => Some(unknown(ReferenceKind::Column, std::slice::from_ref(own))),
            }
        })
    }
}

fn unknown(kind: ReferenceKind, path: &[Name]) -> Symbol {
    let name = path.last().map(|name| name.text.clone());
    Symbol::Unknown(kind, name.unwrap_or_default())
}

/// The alias of a column in a select list, if it has one.
fn explicit(output: &OutputColumn) -> Option<&Name> {
    let name = output.name.as_ref()?;
    let is_last = name.range.end == output.range.end && name.range.start > output.range.start;
    let is_itself = match &output.value {
        OutputValue::Column(path) => path.last() == Some(name),
        OutputValue::Star(_) => true,
        OutputValue::Expression(_) => false,
    };
    (is_last && !is_itself).then_some(name)
}

fn explicit_output<'a>(analysis: &'a Analysis, scope: ScopeId, name: &str) -> Option<&'a Name> {
    let mut names = analysis.scope(scope).output.iter().filter_map(explicit);
    names.find(|own| analysis.same(&own.text, name))
}

struct Created {
    kind: ReferenceKind,
    path: Vec<Name>,
    range: Range<usize>,
}

/// The table, view, or function that a statement makes.
fn created(sql: &str, statement: &Statement, dialect: &dyn Dialect) -> Option<Created> {
    let text = &sql[statement.body.clone()];
    let mut words = tokens(text, dialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .peekable();
    let lower = |range: &Range<usize>| text[range.clone()].to_ascii_lowercase();
    if lower(&words.next()?.range) != "create" {
        return None;
    }
    let before = [
        "or",
        "replace",
        "temp",
        "temporary",
        "unlogged",
        "global",
        "local",
        "recursive",
        "materialized",
    ];
    let kind = loop {
        match lower(&words.next()?.range).as_str() {
            "table" | "view" => break ReferenceKind::Table,
            "function" | "procedure" => break ReferenceKind::Function,
            word if before.contains(&word) => {}
            _ => return None,
        }
    };
    let skipped: HashSet<&str> = ["if", "not", "exists"].into();
    let start = statement.body.start;
    let mut path = Vec::new();
    while let Some(token) = words.next() {
        let quoted = token.kind == TokenKind::QuotedIdentifier;
        if path.is_empty() && !quoted && skipped.contains(lower(&token.range).as_str()) {
            continue;
        }
        if !quoted && token.kind != TokenKind::Word {
            break;
        }
        let written = &text[token.range.clone()];
        path.push(Name {
            text: match quoted {
                true => unquote(written),
                false => dialect.fold(written),
            },
            quoted,
            range: token.range.start + start..token.range.end + start,
        });
        if words
            .next_if(|token| &text[token.range.clone()] == ".")
            .is_none()
        {
            break;
        }
    }
    let range = path.last()?.range.clone();
    Some(Created { kind, path, range })
}

fn columns_of(relation: &Relation) -> String {
    let columns = relation.columns.iter().take(MAX_COLUMNS).map(|column| {
        let not_null = if column.nullable { "" } else { " not null" };
        format!("{} {}{not_null}", column.name, column.type_name)
    });
    let mut lines: Vec<_> = columns.collect();
    if relation.columns.len() > MAX_COLUMNS {
        let more = relation.columns.len() - MAX_COLUMNS;
        lines.push(format!("-- and {more} more"));
    }
    lines.join("\n")
}

/// The first lines of a definition.
fn shorten(sql: &str) -> String {
    const LINES: usize = 12;
    const LENGTH: usize = 800;
    let mut lines: Vec<_> = sql.lines().take(LINES).collect();
    if sql.lines().count() > LINES {
        lines.push("…");
    }
    let text = lines.join("\n");
    match text.len() > LENGTH {
        true => format!("{}…", &text[..text.floor_char_boundary(LENGTH)]),
        false => text,
    }
}
