//! A table while somebody works on it.

use std::{collections::HashSet, fmt, sync::Arc};

use serde::{Deserialize, Serialize};

use super::{ChangeOptions, Changed, DdlWriter, Part, Plan, Renames};
use crate::catalog::*;

/// A new table, or changes of an existing one that aren't saved yet.
///
/// Everything in `table` calls columns by their *key*. For a column that
/// exists, that is its present name, and for a new one something made up. So
/// columns can get another name, even that of another column, without anything
/// else having to change. [`TableDesign::shown`] and [`TableDesign::keyed`]
/// translate SQL between the two.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableDesign {
    /// The table and everything a change of it can affect, as the server had
    /// it. `None` for a new table.
    pub baseline: Option<Arc<Catalog>>,
    /// As the server calls it. Without a baseline, this means nothing.
    pub original: ObjectName,
    pub name: ObjectName,
    /// The names of its columns, in the same order as `table.columns`.
    pub names: Vec<String>,
    pub table: Relation,
    /// The sequences of its identity columns, by key.
    pub sequences: Vec<(String, Sequence)>,
    next_key: u32,
}

/// A column of a [`TableDesign`].
#[derive(Debug, Clone, Copy)]
pub struct DesignColumn<'a> {
    pub name: &'a str,
    pub column: &'a Column,
    /// Whether the server has it already.
    pub exists: bool,
}

/// What has to be settled before there can be a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    NoName,
    ColumnWithoutName(usize),
    ColumnTwice(usize),
    ColumnWithoutType(usize),
    /// A key, index, or the like, that lacks something. The text says what.
    Part(String),
    /// Views and the like that use a column which goes.
    InUse {
        column: String,
        by: Vec<ObjectRef>,
    },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoName => f.write_str("The table needs a name."),
            Self::ColumnWithoutName(ix) => write!(f, "Column {} needs a name.", ix + 1),
            Self::ColumnTwice(ix) => {
                write!(f, "Column {} has the name of another one.", ix + 1)
            }
            Self::ColumnWithoutType(ix) => write!(f, "Column {} needs a type.", ix + 1),
            Self::Part(text) => f.write_str(text),
            Self::InUse { column, by } => {
                let names: Vec<_> = by.iter().map(|object| object.name.to_string()).collect();
                let use_ = if names.len() == 1 { "uses" } else { "use" };
                write!(f, "{} still {use_} the column {column}.", names.join(", "))
            }
        }
    }
}

impl TableDesign {
    pub fn create(schema: &str) -> Self {
        let mut design = Self {
            baseline: None,
            original: ObjectName::default(),
            name: ObjectName::new(schema, ""),
            names: Vec::new(),
            table: Relation::default(),
            sequences: Vec::new(),
            next_key: 1,
        };
        design.add_column(0);
        design
    }

    /// `baseline` is what [`Introspect::with_dependents`] has read. `None` if
    /// the table isn't in it.
    pub fn open(baseline: Arc<Catalog>, table: &ObjectName) -> Option<Self> {
        let relation = baseline.relation(table)?.clone();
        let schema = baseline.schema(&table.schema)?;
        let sequences = schema.sequences.iter().filter_map(|sequence| {
            let (owner, column) = sequence.owned_by.as_ref()?;
            (sequence.identity && owner == table).then(|| (column.clone(), sequence.clone()))
        });
        Some(Self {
            original: table.clone(),
            name: table.clone(),
            names: relation.columns.iter().map(|c| c.name.clone()).collect(),
            sequences: sequences.collect(),
            table: relation,
            baseline: Some(baseline),
            next_key: 1,
        })
    }

    /// The table as the server has it.
    pub fn before(&self) -> Option<&Relation> {
        self.baseline.as_ref()?.relation(&self.original)
    }

    pub fn is_changed(&self) -> bool {
        match &self.baseline {
            Some(baseline) => {
                Self::open(baseline.clone(), &self.original).is_none_or(|untouched| {
                    (
                        &untouched.name,
                        &untouched.names,
                        &untouched.table,
                        &untouched.sequences,
                    ) != (&self.name, &self.names, &self.table, &self.sequences)
                })
            }
            None => {
                let empty = Self::create(&self.name.schema);
                !self.name.name.is_empty()
                    || self.names != empty.names
                    || Relation {
                        columns: Vec::new(),
                        ..self.table.clone()
                    } != Relation {
                        columns: Vec::new(),
                        ..empty.table
                    }
                    || self.table.columns.iter().any(|c| !c.type_name.is_empty())
            }
        }
    }

    pub fn column(&self, ix: usize) -> Option<DesignColumn<'_>> {
        let column = self.table.columns.get(ix)?;
        Some(DesignColumn {
            name: self.names.get(ix)?,
            column,
            exists: self.exists(&column.name),
        })
    }

    fn exists(&self, key: &str) -> bool {
        self.before()
            .is_some_and(|before| before.column(key).is_some())
    }

    /// Puts a new column at this place, and gives back its key.
    pub fn add_column(&mut self, ix: usize) -> String {
        let key = loop {
            let key = format!("new column {}", self.next_key);
            self.next_key += 1;
            if self.table.column(&key).is_none() && !self.exists(&key) {
                break key;
            }
        };
        let ix = ix.min(self.table.columns.len());
        self.names.insert(ix, String::new());
        self.table.columns.insert(
            ix,
            Column {
                name: key.clone(),
                nullable: true,
                ..Column::default()
            },
        );
        key
    }

    /// Takes a column out, with the keys, indexes, and the like that can't be
    /// without it.
    pub fn remove_column(&mut self, ix: usize) {
        if ix >= self.table.columns.len() {
            return;
        }
        let key = self.table.columns.remove(ix).name;
        self.names.remove(ix);
        self.sequences.retain(|(column, _)| *column != key);
        let table = &mut self.table;
        table.constraints.retain(|c| !c.columns.contains(&key));
        table.foreign_keys.retain(|k| !k.columns.contains(&key));
        table.indexes.retain(|index| {
            !index.columns.contains(&Some(key.clone())) && !index.included.contains(&key)
        });
    }

    /// Whether these two can change places. Most databases only let one choose
    /// the order of columns that are new.
    pub fn can_move(&self, ddl: &dyn DdlWriter, from: usize, to: usize) -> bool {
        let moves = |ix: usize| {
            let column = self.table.columns.get(ix);
            column.is_some_and(|c| ddl.features().column_order || !self.exists(&c.name))
        };
        moves(from) && moves(to)
    }

    pub fn move_column(&mut self, ddl: &dyn DdlWriter, from: usize, to: usize) -> bool {
        if !self.can_move(ddl, from, to) {
            return false;
        }
        let column = self.table.columns.remove(from);
        self.table.columns.insert(to, column);
        let name = self.names.remove(from);
        self.names.insert(to, name);
        true
    }

    pub fn name_of<'a>(&'a self, key: &'a str) -> &'a str {
        let ix = self.table.columns.iter().position(|c| c.name == key);
        ix.and_then(|ix| self.names.get(ix)).map_or(key, |n| n)
    }

    pub fn key_of(&self, name: &str) -> Option<&str> {
        let ix = self.names.iter().position(|other| other == name)?;
        Some(&self.table.columns.get(ix)?.name)
    }

    /// SQL about the table with the names that columns have by now.
    pub fn shown(&self, ddl: &dyn DdlWriter, sql: &str) -> String {
        self.translate(ddl, sql, false)
    }

    /// The other way round, for what somebody has written.
    pub fn keyed(&self, ddl: &dyn DdlWriter, sql: &str) -> String {
        self.translate(ddl, sql, true)
    }

    fn translate(&self, ddl: &dyn DdlWriter, sql: &str, back: bool) -> String {
        let table = ObjectName::new("-", "-");
        let pairs = self.table.columns.iter().zip(&self.names);
        let columns: Vec<_> = pairs
            .filter(|(column, name)| column.name != **name && !name.is_empty())
            .map(|(column, name)| match back {
                true => (table.clone(), name.clone(), column.name.clone()),
                false => (table.clone(), column.name.clone(), name.clone()),
            })
            .collect();
        if columns.is_empty() {
            return sql.to_owned();
        }
        let relation = Relation {
            name: table.name.clone(),
            constraints: vec![Constraint {
                definition: sql.to_owned(),
                ..Constraint::default()
            }],
            ..Relation::default()
        };
        let renames = Renames {
            columns,
            ..Renames::default()
        };
        let renamed = ddl.rename(&only(&table.schema, relation), &renames);
        let relation = renamed.relation(&table);
        let part = relation.and_then(|relation| relation.constraints.first());
        part.map_or_else(|| sql.to_owned(), |part| part.definition.clone())
    }

    /// Writes the definition of a key from its fields. What it has besides
    /// them stays, such as `INCLUDE`.
    pub fn define_constraint(&mut self, ddl: &dyn DdlWriter, ix: usize) {
        let Some(constraint) = self.table.constraints.get_mut(ix) else {
            return;
        };
        let new = ddl.define(Part::Constraint(constraint));
        let old = std::mem::take(&mut constraint.definition);
        constraint.definition = splice(&old, &new).unwrap_or(new);
    }

    pub fn define_foreign_key(&mut self, ddl: &dyn DdlWriter, ix: usize) {
        if let Some(key) = self.table.foreign_keys.get_mut(ix) {
            key.definition = ddl.define(Part::ForeignKey(key));
        }
    }

    pub fn define_index(&mut self, ddl: &dyn DdlWriter, ix: usize) {
        let table = match self.baseline {
            Some(_) => self.original.clone(),
            None => self.name.clone(),
        };
        let columns: Vec<String> = self.table.columns.iter().map(|c| c.name.clone()).collect();
        if let Some(index) = self.table.indexes.get_mut(ix) {
            let named = |key: &IndexKey| {
                let name = ddl.plain_name(&key.expression)?;
                columns.contains(&name).then_some(name)
            };
            index.columns = index.keys.iter().map(named).collect();
            index.definition = ddl.define(Part::Index(&table, index));
        }
    }

    pub fn problems(&self, ddl: &dyn DdlWriter) -> Vec<Problem> {
        let mut problems = Vec::new();
        if self.name.name.trim().is_empty() {
            problems.push(Problem::NoName);
        }
        for (ix, (column, name)) in self.table.columns.iter().zip(&self.names).enumerate() {
            if name.trim().is_empty() {
                problems.push(Problem::ColumnWithoutName(ix));
            } else if self.names[..ix].contains(name) {
                problems.push(Problem::ColumnTwice(ix));
            }
            if column.type_name.trim().is_empty() && !ddl.features().untyped_columns {
                problems.push(Problem::ColumnWithoutType(ix));
            }
        }
        for constraint in &self.table.constraints {
            let is_key = matches!(
                constraint.kind,
                ConstraintKind::PrimaryKey | ConstraintKind::Unique
            );
            if is_key && constraint.columns.is_empty() {
                let what = match constraint.kind {
                    ConstraintKind::PrimaryKey => "The primary key",
                    _ => "A unique key",
                };
                problems.push(Problem::Part(format!("{what} needs a column.")));
            }
            if !is_key && constraint.definition.trim().is_empty() {
                problems.push(Problem::Part("A check needs a condition.".into()));
            }
        }
        for key in &self.table.foreign_keys {
            let text = if key.columns.is_empty() || key.columns.iter().any(String::is_empty) {
                "A foreign key needs a column."
            } else if key.references.name.is_empty() {
                "A foreign key needs a table to refer to."
            } else if !key.referenced_columns.is_empty()
                && (key.referenced_columns.len() != key.columns.len()
                    || key.referenced_columns.iter().any(String::is_empty))
            {
                "Each column of a foreign key needs one to refer to."
            } else {
                continue;
            };
            problems.push(Problem::Part(text.into()));
        }
        for index in self.table.indexes.iter().filter(|index| !index.constraint) {
            let empty = |key: &IndexKey| key.expression.trim().is_empty();
            if index.keys.is_empty() || index.keys.iter().any(empty) {
                problems.push(Problem::Part(
                    "An index needs a column or an expression.".into(),
                ));
            }
        }
        let table = &self.table;
        let constraints = table.constraints.iter().map(|c| (&c.name, &c.comment));
        let keys = table.foreign_keys.iter().map(|k| (&k.name, &k.comment));
        let indexes = table.indexes.iter().map(|i| (&i.name, &i.comment));
        if (constraints.chain(keys).chain(indexes))
            .any(|(name, comment)| name.is_empty() && comment.is_some())
        {
            problems.push(Problem::Part(
                "A key, check, or index with a comment needs a name.".into(),
            ));
        }
        for policy in &self.table.policies {
            if policy.name.trim().is_empty() {
                problems.push(Problem::Part("A policy needs a name.".into()));
            }
        }
        problems.extend(self.in_use());
        let own = ddl.problems(&self.table, &|key| self.name_of(key).to_owned());
        problems.extend(own.into_iter().map(Problem::Part));
        problems
    }

    /// Views that show a column that goes. They would have to go as well.
    fn in_use(&self) -> Vec<Problem> {
        let (Some(baseline), Some(before)) = (&self.baseline, self.before()) else {
            return Vec::new();
        };
        let gone = before
            .columns
            .iter()
            .filter(|column| self.table.column(&column.name).is_none());
        let mut problems = Vec::new();
        for column in gone {
            let mut by = Vec::new();
            for schema in &baseline.schemas {
                for relation in &schema.relations {
                    let needs = relation
                        .depends_on
                        .iter()
                        .any(|object| object.name == self.original);
                    let text = relation.definition.as_deref().unwrap_or_default();
                    if needs && mentions(text, &column.name) {
                        by.push(ObjectRef::new(
                            ObjectKind::Relation(relation.kind),
                            ObjectName::new(schema.name.clone(), relation.name.clone()),
                        ));
                    }
                }
            }
            if !by.is_empty() {
                problems.push(Problem::InUse {
                    column: column.name.clone(),
                    by,
                });
            }
        }
        problems
    }

    /// The two states. Only works out if there are no [problems](Self::problems).
    pub fn changed(&self, ddl: &dyn DdlWriter) -> Changed {
        let from = self.baseline.as_deref().cloned().unwrap_or_default();
        let mut table = self.table.clone();
        let is_new = self.baseline.is_none();
        let at = match is_new {
            true => self.name.clone(),
            false => self.original.clone(),
        };
        table.name.clone_from(&at.name);
        let key: Vec<String> = table
            .primary_key()
            .map(|key| key.columns.clone())
            .unwrap_or_default();
        for column in &mut table.columns {
            // Neither can ever be empty.
            let is_key = key.contains(&column.name) || is_identity(column);
            if is_key && !(ddl.features().nullable_keys && self.exists(&column.name)) {
                column.nullable = false;
            }
            if column.nullable {
                column.not_null = None;
            }
        }
        // The index of a key isn't an index of its own.
        let names: HashSet<String> = table.constraints.iter().map(|c| c.name.clone()).collect();
        table
            .indexes
            .retain(|index| !index.constraint || names.contains(&index.name));

        let mut to = from.clone();
        let mut schema = match to.schema(&at.schema) {
            Some(schema) => (**schema).clone(),
            None => Schema {
                name: at.schema.clone(),
                loaded: true,
                ..Schema::default()
            },
        };
        let old = schema.relation(&at.name).cloned();
        self.settle_sequences(&mut schema, &at, &table);
        schema.relations.retain(|relation| relation.name != at.name);
        schema.relations.push(table);
        schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
        put(&mut to, schema);
        if let Some(old) = old {
            pass_on(&mut to, &at, &old);
        }

        let mut renames = Renames::default();
        if !is_new && self.name != self.original {
            let kind = ObjectKind::Relation(self.table.kind);
            let object = ObjectRef::new(kind, self.original.clone());
            renames.objects.push((object, self.name.clone()));
        }
        let mut all = renames.clone();
        for (column, name) in self.table.columns.iter().zip(&self.names) {
            if column.name != *name {
                let rename = (at.clone(), column.name.clone(), name.clone());
                if self.exists(&column.name) {
                    renames.columns.push(rename.clone());
                }
                all.columns.push(rename);
            }
        }
        // A schema that isn't part of the old state would look like a new one.
        let mut from = from;
        for schema in &to.schemas {
            if from.schema(&schema.name).is_none() {
                let bare = Schema {
                    relations: Vec::new(),
                    sequences: Vec::new(),
                    ..(**schema).clone()
                };
                put(&mut from, bare);
            }
        }
        let to = ddl.rename(&to, &all);
        for schema in &to.schemas {
            if from.schema(&schema.name).is_none() {
                let bare = Schema {
                    name: schema.name.clone(),
                    loaded: true,
                    ..Schema::default()
                };
                put(&mut from, bare);
            }
        }
        Changed { from, to, renames }
    }

    pub fn plan(&self, ddl: &dyn DdlWriter, options: &ChangeOptions) -> Option<Plan> {
        self.changed(ddl).plan(ddl, options)
    }

    /// Sequences of identity columns follow their columns.
    fn settle_sequences(&self, schema: &mut Schema, table: &ObjectName, now: &Relation) {
        let owned = |sequence: &Sequence| {
            let owner = sequence.owned_by.as_ref();
            owner
                .filter(|(name, _)| name == table)
                .map(|(_, c)| c.clone())
        };
        schema.sequences.retain(|sequence| {
            let Some(column) = owned(sequence) else {
                return true;
            };
            !sequence.identity && now.column(&column).is_some()
        });
        for (key, sequence) in &self.sequences {
            let Some(column) = now.column(key).filter(|column| is_identity(column)) else {
                continue;
            };
            let mut sequence = sequence.clone();
            let limit = |name: &str| match name {
                "smallint" => (i64::from(i16::MIN), i64::from(i16::MAX)),
                "integer" => (i64::from(i32::MIN), i64::from(i32::MAX)),
                _ => (i64::MIN, i64::MAX),
            };
            let type_name = match column.type_name.trim().to_lowercase().as_str() {
                "smallint" | "int2" => "smallint",
                "integer" | "int" | "int4" => "integer",
                _ => "bigint",
            };
            if sequence.type_name != type_name {
                let (was, is) = (limit(&sequence.type_name), limit(type_name));
                if sequence.max == was.1 || sequence.max == 0 {
                    sequence.max = is.1;
                }
                if sequence.min == was.0 {
                    sequence.min = is.0;
                }
                sequence.type_name = type_name.to_owned();
            }
            sequence.identity = true;
            sequence.owned_by = Some((table.clone(), key.clone()));
            schema.sequences.push(sequence);
        }
        schema.sequences.sort_by(|a, b| a.name.cmp(&b.name));
    }

    /// Goes on from what the server has now, with the changes made here on
    /// top. What was changed on both sides stays as it is here.
    pub fn rebase(&mut self, now: Arc<Catalog>) -> bool {
        let Some(before) = self.before().cloned() else {
            return false;
        };
        let theirs = Self::open(now.clone(), &self.original);
        // After a part of the changes has run, it may have its new name.
        let Some(theirs) = theirs.or_else(|| Self::open(now, &self.name)) else {
            return false;
        };
        self.original.clone_from(&theirs.original);
        let old_names: Vec<String> = before.columns.iter().map(|c| c.name.clone()).collect();
        let mut names: Vec<(String, String)> = Vec::new();
        for (column, name) in self.table.columns.iter().zip(&self.names) {
            names.push((column.name.clone(), name.clone()));
        }
        let mine = &self.table;
        let new = theirs.table;
        let columns = merge(&before.columns, &mine.columns, &new.columns, |c| &c.name);
        let mut merged = Relation {
            constraints: merge(
                &before.constraints,
                &mine.constraints,
                &new.constraints,
                |c| &c.name,
            ),
            foreign_keys: merge(
                &before.foreign_keys,
                &mine.foreign_keys,
                &new.foreign_keys,
                |k| &k.name,
            ),
            indexes: merge(&before.indexes, &mine.indexes, &new.indexes, |i| &i.name),
            policies: merge(&before.policies, &mine.policies, &new.policies, |p| &p.name),
            columns,
            ..new.clone()
        };
        macro_rules! single {
            ($($field:ident),*) => {$(
                if mine.$field != before.$field {
                    merged.$field.clone_from(&mine.$field);
                }
            )*};
        }
        single!(
            comment,
            owner,
            options,
            unlogged,
            row_security,
            force_row_security,
            tablespace,
            access_method,
            replica_identity,
            triggers,
            rules
        );
        self.names = merged
            .columns
            .iter()
            .map(|column| {
                let known = names.iter().find(|(key, _)| *key == column.name);
                known.map_or_else(|| column.name.clone(), |(_, name)| name.clone())
            })
            .collect();
        for (key, sequence) in theirs.sequences {
            if !self.sequences.iter().any(|(known, _)| *known == key) && !old_names.contains(&key) {
                self.sequences.push((key, sequence));
            }
        }
        self.table = merged;
        self.baseline = theirs.baseline;
        true
    }
}

/// `new` with everything that only `old` has around its list of columns.
fn splice(old: &str, new: &str) -> Option<String> {
    let parts = |sql: &str| {
        let open = sql.find('(')?;
        let (mut depth, mut quote) = (0, None);
        for (at, c) in sql.char_indices().skip_while(|(at, _)| *at < open) {
            match c {
                c if quote == Some(c) => quote = None,
                '"' | '`' if quote.is_none() => quote = Some(c),
                '(' if quote.is_none() => depth += 1,
                ')' if quote.is_none() => {
                    depth -= 1;
                    if depth == 0 {
                        let (head, rest) = sql.split_at(open);
                        let (list, tail) = rest.split_at(at + 1 - open);
                        return Some((head.to_owned(), list.to_owned(), tail.to_owned()));
                    }
                }
                _ => {}
            }
        }
        None
    };
    let ((old_head, _, old_tail), (head, list, tail)) = (parts(old)?, parts(new)?);
    let first = |text: &str| text.split(' ').next().map(str::to_owned);
    if first(&old_head) != first(&head) {
        return None;
    }
    let kept = old_tail
        .find(" DEFERRABLE")
        .map_or(&*old_tail, |at| &old_tail[..at]);
    Some(format!("{old_head}{list}{kept}{tail}"))
}

fn is_identity(column: &Column) -> bool {
    matches!(
        column.generated,
        Generated::IdentityAlways | Generated::IdentityByDefault
    )
}

/// Changes of both sides together. Where both changed the same, `mine` stays.
fn merge<T: Clone + PartialEq>(
    before: &[T],
    mine: &[T],
    theirs: &[T],
    name: impl Fn(&T) -> &String,
) -> Vec<T> {
    let find = |all: &[T], item: &T| all.iter().find(|other| name(other) == name(item)).cloned();
    let mut merged: Vec<T> = Vec::new();
    for item in mine {
        match (find(before, item), find(theirs, item)) {
            (Some(old), Some(now)) if old == *item => merged.push(now),
            // Gone on the other side, and nobody here cared.
            (Some(old), None) if old == *item => {}
            _ => merged.push(item.clone()),
        }
    }
    for item in theirs {
        if find(before, item).is_none() && find(mine, item).is_none() {
            merged.push(item.clone());
        }
    }
    merged
}

fn mentions(sql: &str, name: &str) -> bool {
    let quoted = ['"', '`'].map(|quote| {
        let twice = String::from_iter([quote, quote]);
        format!("{quote}{}{quote}", name.replace(quote, &twice))
    });
    let is_plain = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    quoted.iter().any(|quoted| sql.contains(quoted))
        || sql.split(|c: char| !is_plain(c)).any(|word| word == name)
}

fn only(schema: &str, relation: Relation) -> Catalog {
    let mut catalog = Catalog::default();
    let schema = Schema {
        name: schema.to_owned(),
        loaded: true,
        relations: vec![relation],
        ..Schema::default()
    };
    put(&mut catalog, schema);
    catalog
}

pub(super) fn put(catalog: &mut Catalog, schema: Schema) {
    catalog.schemas.retain(|other| other.name != schema.name);
    catalog.schemas.push(Arc::new(schema));
    catalog.schemas.sort_by(|a, b| a.name.cmp(&b.name));
}

/// A copy of a schema to change. One that isn't known is added to both states
/// first, or it would look like a new one.
pub(super) fn schema_or_new(from: &mut Catalog, to: &mut Catalog, name: &str) -> Schema {
    if let Some(schema) = to.schema(name) {
        return (**schema).clone();
    }
    let schema = Schema {
        name: name.to_owned(),
        loaded: true,
        ..Schema::default()
    };
    put(from, schema.clone());
    put(to, schema.clone());
    schema
}

/// What a table changes about its columns also changes in those that have
/// them from it.
fn pass_on(catalog: &mut Catalog, parent: &ObjectName, before: &Relation) {
    let mut open = vec![(parent.clone(), before.clone())];
    while let Some((parent, before)) = open.pop() {
        let Some(now) = catalog.relation(&parent).cloned() else {
            continue;
        };
        let mut found = Vec::new();
        for schema in &catalog.schemas {
            for relation in &schema.relations {
                let of = relation.partition_of.as_ref();
                if relation.inherits.contains(&parent)
                    || of.is_some_and(|partition| partition.parent == parent)
                {
                    found.push((schema.name.clone(), relation.clone()));
                }
            }
        }
        for (schema_name, old) in found {
            let mut child = old.clone();
            child.columns.retain(|column| {
                let was = before.column(&column.name).is_some();
                !(column.inherited && was && now.column(&column.name).is_none())
            });
            for column in &now.columns {
                let was = before.column(&column.name);
                let Some(own) = child.columns.iter_mut().find(|c| c.name == column.name) else {
                    if was.is_none() {
                        child.columns.push(Column {
                            inherited: true,
                            ..column.clone()
                        });
                    }
                    continue;
                };
                let Some(was) = was else {
                    continue;
                };
                if was.type_name != column.type_name || was.collation != column.collation {
                    own.type_name.clone_from(&column.type_name);
                    own.collation.clone_from(&column.collation);
                }
                if was.nullable != column.nullable {
                    own.nullable = column.nullable;
                    own.not_null = None;
                }
                if own.default == was.default {
                    own.default.clone_from(&column.default);
                }
                if own.generated == was.generated {
                    own.generated = column.generated.clone();
                }
            }
            let name = ObjectName::new(schema_name.clone(), old.name.clone());
            let Some(schema) = catalog.schema(&schema_name) else {
                continue;
            };
            let mut schema = (**schema).clone();
            for relation in &mut schema.relations {
                if relation.name == child.name {
                    relation.clone_from(&child);
                }
            }
            put(catalog, schema);
            open.push((name, old));
        }
    }
}

/// Whether two states are the same, but for what doesn't matter to a change:
/// the numbers of objects and how many rows there are.
pub fn same_objects(a: &Catalog, b: &Catalog) -> bool {
    let bare = |catalog: &Catalog| -> Vec<Schema> {
        let schemas = catalog.schemas.iter().filter(|schema| !schema.system);
        let schemas = schemas.map(|schema| {
            let mut schema = (**schema).clone();
            schema.id = 0;
            for relation in &mut schema.relations {
                relation.id = 0;
                relation.estimated_rows = None;
                relation.columns.iter_mut().for_each(|c| c.type_id = 0);
                relation.indexes.iter_mut().for_each(|index| index.id = 0);
            }
            schema
                .routines
                .iter_mut()
                .for_each(|routine| routine.id = 0);
            schema.sequences.iter_mut().for_each(|s| s.id = 0);
            schema.types.iter_mut().for_each(|t| t.id = 0);
            schema
        });
        // Whether others make schemas doesn't matter here.
        let filled = schemas.filter(|schema| {
            !schema.relations.is_empty()
                || !schema.routines.is_empty()
                || !schema.sequences.is_empty()
                || !schema.types.is_empty()
                || !schema.events.is_empty()
        });
        filled.collect()
    };
    bare(a) == bare(b) && a.server == b.server
}

#[cfg(test)]
mod tests {
    use super::splice;

    #[test]
    fn a_key_keeps_what_it_has_besides_its_columns() {
        let old = "UNIQUE NULLS NOT DISTINCT (\"a)\", b) INCLUDE (c) DEFERRABLE INITIALLY DEFERRED";
        let new = "UNIQUE (b) DEFERRABLE";
        assert_eq!(
            splice(old, new).unwrap(),
            "UNIQUE NULLS NOT DISTINCT (b) INCLUDE (c) DEFERRABLE"
        );
        assert!(splice("PRIMARY KEY (a)", new).is_none());
        assert!(splice("", new).is_none());
    }
}
