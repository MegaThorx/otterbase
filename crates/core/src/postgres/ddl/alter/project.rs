//! The old state as it is right after the renames, so that what is left to
//! compare are real changes. The server rewrites definitions when something in
//! them is renamed, and so does this.

use std::{collections::HashMap, sync::Arc};

use super::super::{id, parts::name_of_token};
use crate::{
    Dialect as _,
    catalog::*,
    ddl::Renames,
    dialect::{TokenKind, tokens},
    postgres::PostgresDialect,
    sql::analysis::{Origin, OutputValue, ReferenceKind, Resolver, SourceKind, analyze},
};

/// Stands behind the name of what has to make room for something that is
/// renamed to that name. It never gets into SQL, except for labels.
pub const GONE: &str = " (gone)";

/// Names are only unique within one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    Relation,
    Type,
    Routine,
}

impl Class {
    pub fn of(kind: ObjectKind) -> Self {
        match kind {
            ObjectKind::Type(_) => Self::Type,
            ObjectKind::Routine(_) => Self::Routine,
            _ => Self::Relation,
        }
    }
}

/// Knows the new name of everything.
#[derive(Default)]
pub struct Names {
    schemas: HashMap<String, String>,
    /// Routines of the same name are only told apart if they are renamed
    /// differently, which text can't show anyway.
    objects: HashMap<(Class, ObjectName), ObjectName>,
    routines: HashMap<(ObjectName, String), ObjectName>,
    /// By the old name of the table.
    columns: HashMap<ObjectName, HashMap<String, String>>,
    labels: HashMap<ObjectName, HashMap<String, String>>,
}

impl Names {
    pub fn new(renames: &Renames) -> Self {
        let mut names = Self::default();
        for (object, new) in &renames.objects {
            let old = object.name.clone();
            match object.kind {
                ObjectKind::Schema => {
                    names.schemas.insert(old.schema, new.schema.clone());
                }
                ObjectKind::Routine(_) => {
                    let signature = object.detail.clone().unwrap_or_default();
                    names.routines.insert((old.clone(), signature), new.clone());
                    names.objects.insert((Class::Routine, old), new.clone());
                }
                kind => {
                    names.objects.insert((Class::of(kind), old), new.clone());
                }
            }
        }
        for (table, old, new) in &renames.columns {
            let columns = names.columns.entry(table.clone()).or_default();
            columns.insert(old.clone(), new.clone());
        }
        for (name, old, new) in &renames.labels {
            let labels = names.labels.entry(name.clone()).or_default();
            labels.insert(old.clone(), new.clone());
        }
        names
    }

    /// Adds what follows from the renames: columns that tables pass on to
    /// others, and what has to make room.
    pub fn complete(&mut self, old: &Catalog) {
        let relations: Vec<(ObjectName, &Relation)> = old
            .schemas
            .iter()
            .flat_map(|schema| {
                let relations = schema.relations.iter();
                relations.map(|r| (ObjectName::new(schema.name.clone(), r.name.clone()), r))
            })
            .collect();
        loop {
            let mut found = Vec::new();
            for (name, relation) in &relations {
                let parents = relation.inherits.iter();
                let parents = parents.chain(relation.partition_of.iter().map(|p| &p.parent));
                for columns in parents.filter_map(|parent| self.columns.get(parent)) {
                    for (old, new) in columns {
                        let column = relation.column(old);
                        if column.is_some_and(|column| column.inherited)
                            && self.column(name, old) == *old
                        {
                            found.push((name.clone(), old.clone(), new.clone()));
                        }
                    }
                }
            }
            if found.is_empty() {
                break;
            }
            for (name, old, new) in found {
                self.columns.entry(name).or_default().insert(old, new);
            }
        }
        for (name, columns) in &mut self.columns {
            let schema = old.schema(&name.schema);
            let relation = schema.and_then(|schema| schema.relation(&name.name));
            let data_type = schema.and_then(|schema| schema.data_type(&name.name));
            let all = relation
                .iter()
                .flat_map(|r| r.columns.iter().map(|c| &c.name));
            let fields = data_type
                .iter()
                .flat_map(|t| t.fields.iter().map(|f| &f.name));
            make_room(columns, all.chain(fields));
        }
        for (name, labels) in &mut self.labels {
            let schema = old.schema(&name.schema);
            let data_type = schema.and_then(|schema| schema.data_type(&name.name));
            make_room(labels, data_type.iter().flat_map(|t| &t.labels));
        }
        make_room(&mut self.schemas, old.schemas.iter().map(|s| &s.name));
        let taken: Vec<(Class, ObjectName)> = self
            .objects
            .iter()
            .filter(|((class, _), _)| *class != Class::Routine)
            .map(|((class, _), new)| (*class, new.clone()))
            .collect();
        for (class, name) in taken {
            // Under the name of the schema as it was.
            for schema in &old.schemas {
                let at = ObjectName::new(schema.name.clone(), name.name.clone());
                let is_there = match class {
                    Class::Type => schema.data_type(&at.name).is_some(),
                    _ => schema.relation(&at.name).is_some() || schema.sequence(&at.name).is_some(),
                };
                if is_there
                    && !self.objects.contains_key(&(class, at.clone()))
                    && self.object(class, &at) == name
                {
                    let gone = ObjectName::new(name.schema.clone(), name.name.clone() + GONE);
                    self.objects.insert((class, at), gone);
                }
            }
        }
        let taken = self.routines.iter();
        let taken = taken.map(|(old, new)| (old.1.clone(), new.clone()));
        let taken: Vec<(String, ObjectName)> = taken.collect();
        for (signature, name) in taken {
            for schema in &old.schemas {
                let at = (
                    ObjectName::new(schema.name.clone(), name.name.clone()),
                    signature.clone(),
                );
                let is_taken = schema
                    .routines
                    .iter()
                    .any(|routine| routine.name == name.name && routine.signature == signature);
                if is_taken
                    && !self.routines.contains_key(&at)
                    && self.routine(&at.0, &signature) == name
                {
                    let gone = ObjectName::new(name.schema.clone(), name.name.clone() + GONE);
                    self.routines.insert(at, gone);
                }
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.schemas.is_empty()
            && self.objects.is_empty()
            && self.columns.is_empty()
            && self.labels.is_empty()
    }

    pub fn schema(&self, name: &str) -> String {
        self.schemas
            .get(name)
            .map_or_else(|| name.to_owned(), Clone::clone)
    }

    pub fn object(&self, class: Class, name: &ObjectName) -> ObjectName {
        match self.objects.get(&(class, name.clone())) {
            Some(new) => new.clone(),
            None => ObjectName::new(self.schema(&name.schema), name.name.clone()),
        }
    }

    fn routine(&self, name: &ObjectName, signature: &str) -> ObjectName {
        match self.routines.get(&(name.clone(), signature.to_owned())) {
            Some(new) => new.clone(),
            None => ObjectName::new(self.schema(&name.schema), name.name.clone()),
        }
    }

    pub fn column(&self, table: &ObjectName, column: &str) -> String {
        let columns = self.columns.get(table);
        let new = columns.and_then(|columns| columns.get(column));
        new.map_or_else(|| column.to_owned(), Clone::clone)
    }

    /// Rewrites the names in SQL that the server has written. With `table`,
    /// names that stand alone are its columns.
    fn text(&self, sql: &str, table: Option<&ObjectName>) -> String {
        if self.is_empty() {
            return sql.to_owned();
        }
        let tokens: Vec<_> = tokens(sql, PostgresDialect.lex_rules())
            .filter(|token| token.kind != TokenKind::Comment)
            .collect();
        let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
        let is_name = |ix: usize| {
            tokens.get(ix).is_some_and(|token| {
                matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
            })
        };
        let columns = table.and_then(|table| self.columns.get(table));
        let mut out = String::with_capacity(sql.len());
        let mut done = 0;
        let mut replace = |range: std::ops::Range<usize>, new: &str| {
            out.push_str(&sql[done..range.start]);
            out.push_str(new);
            done = range.end;
        };
        let mut at = 0;
        while at < tokens.len() {
            let token = &tokens[at];
            if token.kind == TokenKind::String {
                if text(at + 1) == ":" && text(at + 2) == ":" {
                    let range = token.range.clone();
                    if let Some(new) =
                        self.literal(&sql[range.clone()], &type_after(sql, &tokens, at + 3))
                    {
                        replace(range, &new);
                    }
                }
                at += 1;
                continue;
            }
            if !is_name(at) {
                at += 1;
                continue;
            }
            // `a.b.c` in one piece
            let mut path = vec![at];
            while text(path[path.len() - 1] + 1) == "." && is_name(path[path.len() - 1] + 2) {
                path.push(path[path.len() - 1] + 2);
            }
            let end = path[path.len() - 1] + 1;
            let name = |ix: usize| name_of_token(text(ix));
            let is_type = at >= 2 && text(at - 1) == ":" && text(at - 2) == ":";
            if path.len() == 1 {
                let before = text(at.wrapping_sub(1)).to_ascii_uppercase();
                let names_something_else = is_type
                    || text(end) == "("
                    || matches!(
                        before.as_str(),
                        "INDEX"
                            | "CONSTRAINT"
                            | "TRIGGER"
                            | "POLICY"
                            | "RULE"
                            | "STATISTICS"
                            | "FUNCTION"
                            | "COLLATE"
                            | "AS"
                            | "USING"
                    );
                let new = columns.and_then(|columns| columns.get(&name(at)));
                if let (Some(new), false) = (new, names_something_else) {
                    replace(tokens[at].range.clone(), &id(new));
                }
                at = end;
                continue;
            }
            let first = name(path[0]);
            let own = matches!(first.as_str(), "old" | "new")
                || table.is_some_and(|table| table.name == first);
            if path.len() == 2
                && own
                && let Some(new) = columns.and_then(|columns| columns.get(&name(path[1])))
            {
                replace(tokens[path[1]].range.clone(), &id(new));
                at = end;
                continue;
            }
            let old = ObjectName::new(first, name(path[1]));
            let class = match text(end) {
                _ if is_type => Class::Type,
                "(" if self.objects.contains_key(&(Class::Routine, old.clone())) => Class::Routine,
                _ if self.objects.contains_key(&(Class::Relation, old.clone())) => Class::Relation,
                _ => Class::Type,
            };
            // The type of a row is called like its table.
            let class = match class {
                Class::Type if !self.objects.contains_key(&(Class::Type, old.clone())) => {
                    Class::Relation
                }
                class => class,
            };
            let new = self.object(class, &old);
            if new != old && (new.schema != old.schema || new.name != old.name) {
                if new.schema != old.schema {
                    replace(tokens[path[0]].range.clone(), &id(&new.schema));
                }
                if new.name != old.name {
                    replace(tokens[path[1]].range.clone(), &id(&new.name));
                }
            }
            if let Some(third) = path.get(2) {
                let column = name(*third);
                let new = self.column(&old, &column);
                if new != column {
                    replace(tokens[*third].range.clone(), &id(&new));
                }
            }
            at = end;
        }
        out.push_str(&sql[done..]);
        out
    }

    /// `'shop.orders_id_seq'::regclass`, or the label of an enum.
    fn literal(&self, literal: &str, type_name: &ObjectName) -> Option<String> {
        let inner = literal.strip_prefix('\'')?.strip_suffix('\'')?;
        let inner = inner.replace("''", "'");
        if type_name.name == "regclass" {
            let new = self.text(&inner, None);
            return (new != inner).then(|| PostgresDialect.quote_literal(&new));
        }
        let new = self.labels.get(type_name)?.get(&inner)?;
        Some(PostgresDialect.quote_literal(new))
    }

    /// Rewrites a query. The server gives columns whose name changed an alias,
    /// so that the names of the result stay.
    fn query(&self, sql: &str, old: &Catalog) -> String {
        if self.columns.is_empty() && self.objects.is_empty() {
            return self.text(sql, None);
        }
        let analysis = analyze(sql, 0..sql.len(), &PostgresDialect);
        let resolver = Resolver {
            analysis: &analysis,
            catalog: old,
            search_path: &[],
        };
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for reference in &analysis.references {
            if reference.kind != ReferenceKind::Column {
                continue;
            }
            let Some((source, column)) = resolver.column(reference.scope, &reference.path) else {
                continue;
            };
            // Without an alias, a table goes by its own name.
            if let (SourceKind::Table(table), None, [qualifier, _]) =
                (&source.kind, &source.alias, reference.path.as_slice())
                && let [schema, name] = table.as_slice()
            {
                let old = ObjectName::new(schema.text.clone(), name.text.clone());
                let new = self.object(Class::Relation, &old);
                if new.name != old.name {
                    edits.push((qualifier.range.clone(), id(&new.name)));
                }
            }
            let (Origin::Table(table, column), Some(last)) =
                (&column.origin, reference.path.last())
            else {
                continue;
            };
            let new = self.column(table, column);
            // Behind an alias of its own, the name is the same as ever.
            if new != *column && last.text == *column {
                edits.push((last.range.clone(), id(&new)));
            }
        }
        for output in analysis.scopes.iter().flat_map(|scope| &scope.output) {
            if let (OutputValue::Column(path), Some(name)) = (&output.value, &output.name)
                && let Some(last) = path.last()
                && last.range == name.range
                && let Some(edit) = edits.iter_mut().find(|(range, _)| *range == last.range)
            {
                edit.1 += &format!(" AS {}", id(&last.text));
            }
        }
        edits.sort_by_key(|(range, _)| range.start);
        edits.dedup_by_key(|(range, _)| range.start);
        let mut out = String::new();
        let mut done = 0;
        for (range, new) in edits {
            out.push_str(&sql[done..range.start]);
            out.push_str(&new);
            done = range.end;
        }
        out.push_str(&sql[done..]);
        self.text(&out, None)
    }

    pub fn reference(&self, object: &ObjectRef) -> ObjectRef {
        let mut object = object.clone();
        object.name = match (object.kind, &object.detail) {
            (ObjectKind::Routine(_), Some(signature)) => self.routine(&object.name, signature),
            (kind, _) => self.object(Class::of(kind), &object.name),
        };
        if let (ObjectKind::Routine(_), Some(signature)) = (object.kind, &mut object.detail) {
            *signature = self.text(signature, None);
        }
        object
    }

    /// The whole catalog under its new names.
    pub fn project(&self, old: &Catalog) -> Catalog {
        if self.is_empty() {
            return old.clone();
        }
        let mut schemas: HashMap<String, Schema> = HashMap::new();
        for schema in &old.schemas {
            let name = self.schema(&schema.name);
            let bare = Schema {
                name: name.clone(),
                relations: Vec::new(),
                routines: Vec::new(),
                sequences: Vec::new(),
                types: Vec::new(),
                ..(**schema).clone()
            };
            schemas.insert(name, bare);
        }
        let mut put = |name: &ObjectName, add: &mut dyn FnMut(&mut Schema)| {
            let schema = schemas
                .entry(name.schema.clone())
                .or_insert_with(|| Schema {
                    name: name.schema.clone(),
                    loaded: true,
                    ..Schema::default()
                });
            add(schema);
        };
        for schema in &old.schemas {
            let at = |name: &str| ObjectName::new(schema.name.clone(), name);
            for relation in &schema.relations {
                let old_name = at(&relation.name);
                let new = self.object(Class::Relation, &old_name);
                let relation = self.relation(&old_name, relation, old);
                put(&new, &mut |schema| schema.relations.push(relation.clone()));
            }
            for routine in &schema.routines {
                let new = self.routine(&at(&routine.name), &routine.signature);
                let mut routine = Routine {
                    name: new.name.clone(),
                    arguments: self.text(&routine.arguments, None),
                    signature: self.text(&routine.signature, None),
                    returns: routine.returns.as_ref().map(|r| self.text(r, None)),
                    definition: routine.definition.as_ref().map(|d| self.text(d, None)),
                    depends_on: self.references(&routine.depends_on),
                    ..routine.clone()
                };
                // Only here the name itself tells which one is meant.
                if let Some(definition) = &mut routine.definition
                    && let Some(header) = super::super::parts::routine_header(definition)
                {
                    let name = super::super::qualified(&new);
                    definition.replace_range(header.name_range, &name);
                }
                put(&new, &mut |schema| schema.routines.push(routine.clone()));
            }
            for sequence in &schema.sequences {
                let new = self.object(Class::Relation, &at(&sequence.name));
                let owned_by = sequence.owned_by.as_ref().map(|(table, column)| {
                    let column = self.column(table, column);
                    (self.object(Class::Relation, table), column)
                });
                let sequence = Sequence {
                    name: new.name.clone(),
                    owned_by,
                    ..sequence.clone()
                };
                put(&new, &mut |schema| schema.sequences.push(sequence.clone()));
            }
            for data_type in &schema.types {
                let old_name = at(&data_type.name);
                let new = self.object(Class::Type, &old_name);
                let mut data_type = data_type.clone();
                data_type.name.clone_from(&new.name);
                if let Some(labels) = self.labels.get(&old_name) {
                    for label in &mut data_type.labels {
                        if let Some(new) = labels.get(label) {
                            label.clone_from(new);
                        }
                    }
                }
                for field in &mut data_type.fields {
                    field.name = self.column(&old_name, &field.name);
                    field.type_name = self.text(&field.type_name, None);
                }
                if let Some(domain) = &mut data_type.domain {
                    domain.base_type = self.text(&domain.base_type, None);
                    domain.default = domain.default.as_ref().map(|d| self.text(d, None));
                    for (_, check) in &mut domain.checks {
                        *check = self.text(check, None);
                    }
                }
                for part in &mut data_type.parts {
                    *part = self.text(part, None);
                }
                data_type.depends_on = self.references(&data_type.depends_on);
                put(&new, &mut |schema| schema.types.push(data_type.clone()));
            }
        }
        let mut schemas: Vec<_> = schemas.into_values().collect();
        schemas.sort_by(|a, b| a.name.cmp(&b.name));
        for schema in &mut schemas {
            schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
            schema.sequences.sort_by(|a, b| a.name.cmp(&b.name));
            schema.types.sort_by(|a, b| a.name.cmp(&b.name));
            schema
                .routines
                .sort_by(|a, b| (&a.name, &a.signature).cmp(&(&b.name, &b.signature)));
        }
        Catalog {
            schemas: schemas.into_iter().map(Arc::new).collect(),
            server: old.server.as_ref().map(|server| self.server(server)),
        }
    }

    fn server(&self, server: &Arc<ServerObjects>) -> Arc<ServerObjects> {
        let mut server = (**server).clone();
        for extension in &mut server.extensions {
            extension.schema = self.schema(&extension.schema);
        }
        for item in server.publications.iter_mut().flat_map(|p| &mut p.contents) {
            *item = match item.strip_prefix("TABLES IN SCHEMA ") {
                Some(schema) => {
                    let schema = self.schema(&name_of_token(schema));
                    format!("TABLES IN SCHEMA {}", id(&schema))
                }
                None => self.text(item, None),
            };
        }
        Arc::new(server)
    }

    fn references(&self, objects: &[ObjectRef]) -> Vec<ObjectRef> {
        objects
            .iter()
            .map(|object| self.reference(object))
            .collect()
    }

    fn relation(&self, name: &ObjectName, relation: &Relation, old: &Catalog) -> Relation {
        let mut new = relation.clone();
        new.name = self.object(Class::Relation, name).name;
        let own = |sql: &str| self.text(sql, Some(name));
        let own_option = |sql: &Option<String>| sql.as_ref().map(|sql| own(sql));
        let columns = |names: &[String]| -> Vec<String> {
            names
                .iter()
                .map(|column| self.column(name, column))
                .collect()
        };
        for column in &mut new.columns {
            column.name = self.column(name, &column.name);
            column.type_name = self.text(&column.type_name, None);
            column.default = own_option(&column.default);
            column.generated = match &column.generated {
                Generated::Stored(sql) => Generated::Stored(own(sql)),
                Generated::Virtual(sql) => Generated::Virtual(own(sql)),
                other => other.clone(),
            };
        }
        for constraint in &mut new.constraints {
            constraint.columns = columns(&constraint.columns);
            constraint.definition = own(&constraint.definition);
        }
        for key in &mut new.foreign_keys {
            let target = key.references.clone();
            key.columns = columns(&key.columns);
            for column in &mut key.referenced_columns {
                *column = self.column(&target, column);
            }
            key.references = self.object(Class::Relation, &target);
            if let Some((before, after)) = key.definition.split_once(" REFERENCES ") {
                let (list, rest) = match after.rfind(")") {
                    // `ON DELETE SET NULL (a)` names columns of this table.
                    _ if after.contains(" SET NULL (") || after.contains(" SET DEFAULT (") => {
                        let at = after.find(')').map_or(after.len(), |at| at + 1);
                        after.split_at(at)
                    }
                    Some(at) => after.split_at(at + 1),
                    None => (after, ""),
                };
                key.definition = format!(
                    "{} REFERENCES {}{}",
                    own(before),
                    self.text(list, Some(&target)),
                    own(rest)
                );
            }
        }
        for index in &mut new.indexes {
            for column in index.columns.iter_mut().flatten() {
                *column = self.column(name, column);
            }
            index.included = columns(&index.included);
            index.definition = own(&index.definition);
            index.predicate = own_option(&index.predicate);
            for key in &mut index.keys {
                key.expression = own(&key.expression);
            }
        }
        for trigger in &mut new.triggers {
            trigger.definition = own(&trigger.definition);
            trigger.function = self.object(Class::Routine, &trigger.function);
        }
        for policy in &mut new.policies {
            policy.using = own_option(&policy.using);
            policy.check = own_option(&policy.check);
        }
        for rule in &mut new.rules {
            rule.definition = own(&rule.definition);
        }
        for statistics in &mut new.statistics {
            statistics.definition = own(&statistics.definition);
            statistics.name.schema = self.schema(&statistics.name.schema);
        }
        new.partition_key = own_option(&new.partition_key);
        if let Some(partition) = &mut new.partition_of {
            partition.parent = self.object(Class::Relation, &partition.parent);
        }
        for parent in &mut new.inherits {
            *parent = self.object(Class::Relation, parent);
        }
        new.of_type = new.of_type.as_ref().map(|name| self.text(name, None));
        new.definition = new.definition.as_ref().map(|sql| self.query(sql, old));
        new.depends_on = self.references(&new.depends_on);
        new
    }
}

fn make_room<'x>(names: &mut HashMap<String, String>, all: impl Iterator<Item = &'x String>) {
    let new: Vec<String> = names.values().cloned().collect();
    for name in all.filter(|name| new.contains(name)) {
        let gone = || format!("{name}{GONE}");
        names.entry(name.clone()).or_insert_with(gone);
    }
}

/// The type that follows `::`.
fn type_after(sql: &str, tokens: &[crate::dialect::Token], at: usize) -> ObjectName {
    let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
    match text(at + 1) {
        "." => ObjectName::new(name_of_token(text(at)), name_of_token(text(at + 2))),
        _ => ObjectName::new("", name_of_token(text(at))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        let table = ObjectName::new("shop", "orders");
        let object = |kind, old: &str, new: &str| {
            let old = ObjectRef::new(kind, ObjectName::new("shop", old));
            (old, ObjectName::new("shop", new))
        };
        Names::new(&Renames {
            objects: vec![
                object(ObjectKind::Relation(RelationKind::Table), "orders", "Order"),
                object(ObjectKind::Sequence, "orders_id_seq", "ids"),
                object(ObjectKind::Type(DataTypeKind::Enum), "mood", "feeling"),
            ],
            columns: vec![
                (table.clone(), "id".into(), "number".into()),
                (table, "lower".into(), "the end".into()),
            ],
            labels: vec![(
                ObjectName::new("shop", "mood"),
                "bad".into(),
                "it's bad".into(),
            )],
        })
    }

    #[test]
    fn names_change_and_everything_else_stays() {
        let names = names();
        let table = ObjectName::new("shop", "orders");
        for (old, new) in [
            ("CHECK ((id > 0))", "CHECK ((number > 0))"),
            (
                "CHECK ((lower(\"lower\") = 'id'::text))",
                "CHECK ((lower(\"the end\") = 'id'::text))",
            ),
            (
                "CREATE INDEX id ON shop.orders USING btree (id)",
                "CREATE INDEX id ON shop.\"Order\" USING btree (number)",
            ),
            (
                "nextval('shop.orders_id_seq'::regclass)",
                "nextval('shop.ids'::regclass)",
            ),
            ("'bad'::shop.mood", "'it''s bad'::shop.feeling"),
            ("'bad'::text", "'bad'::text"),
            (
                "CREATE TRIGGER id BEFORE UPDATE OF id ON shop.orders FOR EACH ROW \
                 WHEN ((old.id > new.id)) EXECUTE FUNCTION shop.id()",
                "CREATE TRIGGER id BEFORE UPDATE OF number ON shop.\"Order\" FOR EACH ROW \
                 WHEN ((old.number > new.number)) EXECUTE FUNCTION shop.id()",
            ),
        ] {
            assert_eq!(names.text(old, Some(&table)), new);
        }
        assert_eq!(names.text("id", None), "id");
    }

    #[test]
    fn queries_keep_the_names_of_their_result() {
        let relation = |name: &str| Relation {
            name: name.into(),
            columns: ["id", "note"]
                .map(|name| Column {
                    name: name.into(),
                    ..Column::default()
                })
                .into(),
            ..Relation::default()
        };
        let catalog = Catalog {
            schemas: vec![Arc::new(Schema {
                name: "shop".into(),
                loaded: true,
                relations: vec![relation("customers"), relation("orders")],
                ..Schema::default()
            })],
            server: None,
        };
        let old = " SELECT o.id,\n    c.id AS customer\n   FROM shop.orders o,\n    \
                   shop.customers c\n  WHERE o.id = c.id;";
        assert_eq!(
            names().query(old, &catalog),
            " SELECT o.number AS id,\n    c.id AS customer\n   FROM shop.\"Order\" o,\n    \
             shop.customers c\n  WHERE o.number = c.id;"
        );
    }
}
