use std::ops::Range;

use super::{Analysis, Cte, Name, OutputValue, ScopeId, Source, SourceKind};
use crate::{
    TypeCategory,
    catalog::{Catalog, ObjectName, Relation, Routine, Schema},
};

/// Queries that use queries that use queries … stop here.
const MAX_DEPTH: usize = 16;
/// More columns than any table can have. Queries that select everything from
/// each other several times could otherwise grow without an end.
const MAX_COLUMNS: usize = 5_000;

/// Looks up what the names of an [`Analysis`] stand for in a catalog.
#[derive(Clone, Copy)]
pub struct Resolver<'a> {
    pub analysis: &'a Analysis,
    pub catalog: &'a Catalog,
    /// The schemas where names without a schema are looked for, in order.
    pub search_path: &'a [String],
}

/// What a name in `from` stands for.
#[derive(Debug, Clone, Copy)]
pub enum Table<'a> {
    Relation(&'a Schema, &'a Relation),
    /// A `with` query.
    Cte(&'a Cte),
    /// A subquery with its scope.
    Query(ScopeId),
    Function(&'a Schema, &'a Routine),
}

/// A column that can be used in a query.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedColumn {
    pub name: String,
    /// Empty if it isn't known.
    pub type_name: String,
    pub category: TypeCategory,
    pub nullable: bool,
    pub comment: Option<String>,
    /// Where it comes from, if it isn't computed.
    pub origin: Origin,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Origin {
    /// A column of a table in the database.
    Table(ObjectName, String),
    /// A part of the select list of a subquery or CTE.
    Query(Range<usize>),
    #[default]
    Unknown,
}

impl<'a> Resolver<'a> {
    /// Finds a table or view by its name, with or without a schema.
    pub fn relation(&self, path: &[Name]) -> Option<(&'a Schema, &'a Relation)> {
        let (name, schema) = split(path)?;
        self.schemas(schema).find_map(|schema| {
            let relation = schema.relation(&name.text).or_else(|| {
                let mut all = schema.relations.iter();
                all.find(|relation| self.differs_in_case(&relation.name, &name.text))
            });
            Some((schema, relation?))
        })
    }

    /// Finds the functions with a name. There can be several, with different
    /// arguments.
    pub fn routines(&self, path: &[Name]) -> Vec<(&'a Schema, &'a Routine)> {
        let mut found = Vec::new();
        let Some((name, schema)) = split(path) else {
            return found;
        };
        for schema in self.schemas(schema) {
            // Sorted by name.
            let from = schema
                .routines
                .partition_point(|routine| routine.name < name.text);
            let same = schema.routines[from..]
                .iter()
                .take_while(|routine| routine.name == name.text);
            found.extend(same.map(|routine| (schema, routine)));
            let others = schema.routines.iter();
            let others = others.filter(|other| self.differs_in_case(&other.name, &name.text));
            found.extend(others.map(|routine| (schema, routine)));
        }
        found
    }

    /// Whether names are the same only because case doesn't count.
    fn differs_in_case(&self, a: &str, b: &str) -> bool {
        self.analysis.ignores_case && a != b && self.analysis.same(a, b)
    }

    /// One schema, or those of the search path.
    fn schemas(&self, name: Option<&Name>) -> impl Iterator<Item = &'a Schema> + use<'a> {
        let find = |name: &str| {
            let schema = self.catalog.schema(name).or_else(|| {
                let mut all = self.catalog.schemas.iter();
                all.find(|schema| self.differs_in_case(&schema.name, name))
            });
            schema.map(|schema| &**schema)
        };
        let found: Vec<_> = match name {
            Some(name) => find(&name.text).into_iter().collect(),
            None => self
                .search_path
                .iter()
                .filter_map(|name| find(name))
                .collect(),
        };
        found.into_iter()
    }

    /// What a table of a query is, as seen from the scope it stands in.
    /// `None` if there is nothing of that name, or it wasn't read yet.
    pub fn table(&self, scope: ScopeId, source: &'a Source) -> Option<Table<'a>> {
        match &source.kind {
            SourceKind::Subquery(query) => Some(Table::Query(*query)),
            SourceKind::Table(path) => {
                if let [name] = path.as_slice()
                    && let Some(cte) = self.analysis.cte(scope, &name.text)
                {
                    return Some(Table::Cte(cte));
                }
                self.relation(path)
                    .map(|(schema, relation)| Table::Relation(schema, relation))
            }
            SourceKind::Function(path) => {
                let found = self.routines(path).into_iter().next();
                found.map(|(schema, routine)| Table::Function(schema, routine))
            }
        }
    }

    /// The columns of a table of a query, by the names the query uses. `None`
    /// if they aren't known, which is different from there being none.
    pub fn columns(&self, scope: ScopeId, source: &'a Source) -> Option<Vec<ResolvedColumn>> {
        self.columns_at(scope, source, 0)
    }

    fn columns_at(
        &self,
        scope: ScopeId,
        source: &'a Source,
        depth: usize,
    ) -> Option<Vec<ResolvedColumn>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut columns = match self.table(scope, source)? {
            Table::Relation(schema, relation) => relation_columns(schema, relation),
            Table::Query(query) => self.output_at(query, depth + 1)?,
            Table::Cte(cte) => {
                let mut columns = match cte.scope {
                    Some(query) => self.output_at(query, depth + 1),
                    None => None,
                };
                if columns.is_none() && !cte.columns.is_empty() {
                    columns = Some(Vec::new());
                }
                let mut columns = columns?;
                rename(&mut columns, &cte.columns);
                columns
            }
            Table::Function(_, routine) => function_columns(routine, source.name())?,
        };
        rename(&mut columns, &source.columns);
        Some(columns)
    }

    /// The columns a query gives back.
    pub fn output(&self, query: ScopeId) -> Option<Vec<ResolvedColumn>> {
        self.output_at(query, 0)
    }

    fn output_at(&self, query: ScopeId, depth: usize) -> Option<Vec<ResolvedColumn>> {
        let scope = self.analysis.scope(query);
        let mut columns = Vec::new();
        for output in &scope.output {
            let unknown = ResolvedColumn {
                name: output
                    .name
                    .as_ref()
                    .map_or_else(|| "?column?".into(), |name| name.text.clone()),
                type_name: String::new(),
                category: TypeCategory::Other,
                nullable: true,
                comment: None,
                origin: Origin::Query(output.range.clone()),
            };
            match &output.value {
                OutputValue::Star(path) => {
                    let sources = scope
                        .sources
                        .iter()
                        .filter(|source| matches_path(self.analysis, source, path));
                    for source in sources {
                        columns.extend(self.columns_at(query, source, depth + 1)?);
                    }
                }
                OutputValue::Column(path) => {
                    let found = self.column_at(query, path, depth + 1);
                    columns.push(match found {
                        Some((_, column)) => ResolvedColumn {
                            name: unknown.name,
                            ..column
                        },
                        None => unknown,
                    });
                }
                OutputValue::Expression(type_name) => columns.push(ResolvedColumn {
                    type_name: type_name.clone().unwrap_or_default(),
                    ..unknown
                }),
            }
            if columns.len() > MAX_COLUMNS {
                return None;
            }
        }
        Some(columns)
    }

    /// The column a name in a scope stands for, and the table it belongs to.
    /// The closest table that has it wins.
    pub fn column(&self, scope: ScopeId, path: &[Name]) -> Option<(&'a Source, ResolvedColumn)> {
        self.column_at(scope, path, 0)
    }

    fn column_at(
        &self,
        scope: ScopeId,
        path: &[Name],
        depth: usize,
    ) -> Option<(&'a Source, ResolvedColumn)> {
        let (name, table) = path.split_last()?;
        self.analysis
            .sources(scope)
            .filter(|(_, source)| matches_path(self.analysis, source, table))
            .find_map(|(id, source)| {
                let mut columns = self.columns_at(id, source, depth)?.into_iter();
                let column = columns.find(|column| self.analysis.same(&column.name, &name.text))?;
                Some((source, column))
            })
    }
}

/// The last name of a path, and the schema before it.
fn split(path: &[Name]) -> Option<(&Name, Option<&Name>)> {
    let (name, before) = path.split_last()?;
    Some((name, before.last()))
}

/// Whether `t.*` or `schema.t.*` means this table. An empty path means all.
pub(crate) fn matches_path(analysis: &Analysis, source: &Source, path: &[Name]) -> bool {
    let Some((name, schema)) = split(path) else {
        // `excluded` has to be named.
        return !source.range.is_empty();
    };
    if !source
        .name()
        .is_some_and(|own| analysis.same(own, &name.text))
    {
        return false;
    }
    match (schema, &source.kind) {
        (None, _) => true,
        // Without a schema in `from`, any may be meant.
        (Some(schema), SourceKind::Table(path)) if source.alias.is_none() => split(path)
            .is_some_and(|(_, own)| own.is_none_or(|own| analysis.same(&own.text, &schema.text))),
        _ => false,
    }
}

fn relation_columns(schema: &Schema, relation: &Relation) -> Vec<ResolvedColumn> {
    let columns = relation.columns.iter().map(|column| ResolvedColumn {
        name: column.name.clone(),
        type_name: column.type_name.clone(),
        category: column.category,
        nullable: column.nullable,
        comment: column.comment.clone(),
        origin: Origin::Table(
            ObjectName::new(schema.name.clone(), relation.name.clone()),
            column.name.clone(),
        ),
    });
    columns.collect()
}

/// `returns table (a int, b text)`, or one column named like the function.
fn function_columns(routine: &Routine, name: Option<&str>) -> Option<Vec<ResolvedColumn>> {
    let column = |name: &str, type_name: &str| ResolvedColumn {
        name: name.trim_matches('"').to_owned(),
        type_name: type_name.to_owned(),
        category: TypeCategory::Other,
        nullable: true,
        comment: None,
        origin: Origin::Unknown,
    };
    let returns = routine.returns.as_deref()?;
    let Some(table) = returns
        .strip_prefix("TABLE(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        let single = returns.strip_prefix("SETOF ").unwrap_or(returns);
        let known = single != "record" && !single.contains('.');
        return known.then(|| vec![column(name.unwrap_or(&routine.name), single)]);
    };
    let mut columns = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (at, c) in table.char_indices().chain([(table.len(), ',')]) {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                let (name, type_name) = table[start..at].trim().split_once(' ')?;
                columns.push(column(name, type_name));
                start = at + 1;
            }
            _ => {}
        }
    }
    Some(columns)
}

/// Applies `t (a, b)`. The rest keep their names.
fn rename(columns: &mut Vec<ResolvedColumn>, names: &[Name]) {
    for (ix, name) in names.iter().enumerate() {
        match columns.get_mut(ix) {
            Some(column) => column.name.clone_from(&name.text),
            None => columns.push(ResolvedColumn {
                name: name.text.clone(),
                type_name: String::new(),
                category: TypeCategory::Other,
                nullable: true,
                comment: None,
                origin: Origin::Query(name.range.clone()),
            }),
        }
    }
}
