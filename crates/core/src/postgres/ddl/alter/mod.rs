//! Changes one state of a database into another.
//!
//! The old state is first brought under its new names, see [`project`]. Then
//! [`Fates`] finds out what can be changed in place, and what has to be dropped
//! and created again because the server refuses to change something under it.
//! The statements go into the stages of [`Writer`], which also creates what is
//! new:
//!
//! 1. Drop what goes or comes back, under its old name, dependents first.
//! 2. Rename.
//! 3. Create and change, each object after those it needs.
//! 4. Drop what was needed until then.

mod columns;
mod fates;
mod objects;
mod parts;
mod project;
mod tables;

use std::collections::{HashMap, HashSet};

use super::{Node, Stage, Writer, id, name_of, qualified, relation_word, routine_word, sorted};
use crate::{
    catalog::*,
    ddl::{Change, ChangeOptions, Options, Plan, PlanStep, Renames, Step, Warning},
};
use fates::Fates;
use project::{Class, Names};

/// Tells objects of a database apart. The last part is the signature of a
/// routine.
type Key = (Class, ObjectName, String);

fn key(node: &Node) -> Key {
    let name = |schema: &Schema, name: &str| ObjectName::new(schema.name.clone(), name);
    match node {
        Node::Type(schema, t) => (Class::Type, name(schema, &t.name), String::new()),
        Node::Sequence(schema, s) => (Class::Relation, name(schema, &s.name), String::new()),
        Node::Routine(schema, r) => (Class::Routine, name(schema, &r.name), r.signature.clone()),
        Node::Relation(schema, r) => (Class::Relation, name(schema, &r.name), String::new()),
    }
}

fn key_of(object: &ObjectRef) -> Key {
    let class = Class::of(object.kind);
    let signature = match class {
        Class::Routine => object.detail.clone().unwrap_or_default(),
        _ => String::new(),
    };
    (class, object.name.clone(), signature)
}

fn reference(node: &Node) -> ObjectRef {
    let (_, name, signature) = key(node);
    match node {
        Node::Type(_, t) => ObjectRef::new(ObjectKind::Type(t.kind), name),
        Node::Sequence(..) => ObjectRef::new(ObjectKind::Sequence, name),
        Node::Routine(_, r) => {
            ObjectRef::new(ObjectKind::Routine(r.kind), name).with_detail(signature)
        }
        Node::Relation(_, r) => ObjectRef::new(ObjectKind::Relation(r.kind), name),
    }
}

pub(super) fn rename(catalog: &Catalog, renames: &Renames) -> Catalog {
    let mut names = Names::new(renames);
    names.complete(catalog);
    names.project(catalog)
}

pub(super) fn alter(change: Change<'_>) -> Plan {
    let renames = with_sequences(change);
    let mut names = Names::new(&renames);
    names.complete(change.from);
    let from = names.project(change.from);
    let to = objects::settled(&from, change.to, change.options.include);
    let schemas = compared(&from, &to);
    let (from_nodes, _) = sorted(&schemas.0);
    let (to_nodes, deferred) = sorted(&schemas.1);
    let fates = Fates::find(&from_nodes, &to_nodes, &from, change);
    let mut writer = Writer::new(&to, Options::default());
    writer.texts = change.options.texts.iter().cloned().collect();
    writer.deferred = deferred;
    let mut alter = Alter {
        from: &from,
        to: &to,
        before: change.from,
        options: change.options,
        old: old_names(change.from, &names),
        fates: &fates,
        from_nodes: &from_nodes,
        to_nodes: &to_nodes,
        writer,
        clauses: Vec::new(),
        gone_schemas: Vec::new(),
    };
    alter.schemas(&renames);
    alter.drops();
    alter.renames(&renames);
    alter.contents();
    alter.server();
    alter.drop_schemas();
    alter.finish()
}

/// Sequences follow the column they belong to, so that nobody has to say which
/// one became which.
fn with_sequences(change: Change<'_>) -> Renames {
    let mut renames = change.renames.clone();
    let names = Names::new(&renames);
    let mut by_owner = HashMap::new();
    for schema in &change.to.schemas {
        for sequence in &schema.sequences {
            if let Some(owner) = &sequence.owned_by {
                let name = ObjectName::new(schema.name.clone(), sequence.name.clone());
                by_owner.insert((owner.clone(), sequence.identity), name);
            }
        }
    }
    let mut found = Vec::new();
    for schema in &change.from.schemas {
        for sequence in &schema.sequences {
            let old = ObjectName::new(schema.name.clone(), sequence.name.clone());
            let Some((table, column)) = &sequence.owned_by else {
                continue;
            };
            let owner = (
                (
                    names.object(Class::Relation, table),
                    names.column(table, column),
                ),
                sequence.identity,
            );
            let known = renames.objects.iter().any(|(object, _)| object.name == old);
            let now = names.object(Class::Relation, &old);
            let Some(new) = by_owner.get(&(owner.0.clone(), owner.1)) else {
                continue;
            };
            // A column can have several, of which one has the name already.
            let schema = change.to.schema(&now.schema);
            let same = schema.and_then(|schema| schema.sequence(&now.name));
            let stays = same.is_some_and(|same| same.owned_by.as_ref() == Some(&owner.0));
            if !known && *new != now && !stays {
                found.push((ObjectRef::new(ObjectKind::Sequence, old), new.clone()));
            }
        }
    }
    renames.objects.extend(found);
    renames
}

/// The schemas of both sides that can be compared.
fn compared<'a>(from: &'a Catalog, to: &'a Catalog) -> (Vec<&'a Schema>, Vec<&'a Schema>) {
    let known = |schema: &Schema, other: &Catalog| {
        let other = other.schema(&schema.name);
        !schema.system
            && schema.extension.is_none()
            && schema.loaded
            && other.is_none_or(|other| other.loaded)
    };
    let pick = |catalog: &'a Catalog, other: &Catalog| -> Vec<&'a Schema> {
        let schemas = catalog.schemas.iter().map(|schema| &**schema);
        schemas.filter(|schema| known(schema, other)).collect()
    };
    (pick(from, to), pick(to, from))
}

/// What everything was called, by what it is called now.
struct Old {
    objects: HashMap<Key, ObjectRef>,
    columns: HashMap<(ObjectName, String), String>,
}

fn old_names(from: &Catalog, names: &Names) -> Old {
    let mut old = Old {
        objects: HashMap::new(),
        columns: HashMap::new(),
    };
    let schemas: Vec<&Schema> = from.schemas.iter().map(|schema| &**schema).collect();
    for node in sorted(&schemas).0 {
        let object = reference(&node);
        let new = names.reference(&object);
        let table = object.name.clone();
        let columns: Vec<&String> = match node {
            Node::Relation(_, relation) => relation.columns.iter().map(|c| &c.name).collect(),
            Node::Type(_, data_type) => data_type.fields.iter().map(|f| &f.name).collect(),
            _ => Vec::new(),
        };
        for column in columns {
            let renamed = names.column(&table, column);
            if renamed != *column {
                old.columns
                    .insert((new.name.clone(), renamed), column.clone());
            }
        }
        old.objects.insert(key_of(&new), object);
    }
    old
}

/// One change of a table, and what to know about it.
struct Clause {
    sql: String,
    warnings: Vec<Warning>,
}

struct Alter<'a, 'f> {
    /// The old state under its new names.
    from: &'f Catalog,
    to: &'a Catalog,
    /// The old state as it was.
    before: &'f Catalog,
    options: &'f ChangeOptions,
    old: Old,
    fates: &'f Fates,
    from_nodes: &'f [Node<'f>],
    to_nodes: &'f [Node<'a>],
    writer: Writer<'a>,
    /// What goes into the next `ALTER TABLE`.
    clauses: Vec<Clause>,
    /// They go last, but it is known early which ones.
    gone_schemas: Vec<(Stage, ObjectRef, String)>,
}

impl<'a, 'f> Alter<'a, 'f>
where
    'a: 'f,
{
    fn clause(&mut self, sql: impl Into<String>) {
        self.clause_with(sql, Vec::new());
    }

    fn clause_with(&mut self, sql: impl Into<String>, warnings: Vec<Warning>) {
        let sql = sql.into();
        self.clauses.push(Clause { sql, warnings });
    }

    /// Writes what was collected as one statement, so that rows are written
    /// again only once. `target` is such as `TABLE shop.orders`.
    fn flush(&mut self, stage: Stage, target: &str) {
        let clauses = std::mem::take(&mut self.clauses);
        if clauses.is_empty() {
            return;
        }
        let mut warnings: Vec<Warning> = Vec::new();
        for warning in clauses.iter().flat_map(|clause| &clause.warnings) {
            if !warnings.contains(warning) {
                warnings.push(warning.clone());
            }
        }
        if warnings.contains(&Warning::Rewrites) {
            warnings.retain(|warning| *warning != Warning::Scans);
        }
        let sql = match clauses.as_slice() {
            [one] => format!("ALTER {target} {}", one.sql),
            many => {
                let lines: Vec<_> = many.iter().map(|clause| clause.sql.as_str()).collect();
                format!("ALTER {target}\n    {}", lines.join(",\n    "))
            }
        };
        self.writer.write_with(stage, sql, warnings);
    }

    /// The object as it was called before.
    fn old_object(&self, node: &Node) -> ObjectRef {
        let known = self.old.objects.get(&key(node));
        known.cloned().unwrap_or_else(|| reference(node))
    }

    fn old_column(&self, table: &ObjectName, column: &str) -> String {
        let old = self.old.columns.get(&(table.clone(), column.to_owned()));
        old.map_or_else(|| column.to_owned(), Clone::clone)
    }

    /// The object in the new state, if it is there and stays the same one.
    fn stays(&self, key: &Key) -> bool {
        !self.fates.is_removed(key)
    }

    fn renames(&mut self, renames: &Renames) {
        // Types that make room for another one of their name go first.
        self.put_aside(|name| name.ends_with(project::GONE));
        // Where two swap their names, one has to step aside.
        let mut steps: Vec<(ObjectRef, ObjectName)> = Vec::new();
        let names = Names::new(renames);
        for (object, new) in &renames.objects {
            if object.kind == ObjectKind::Schema {
                continue;
            }
            let key = key_of(&names.reference(object));
            let stays = match self.old.objects.contains_key(&key) {
                true => self.stays(&key) || self.fates.aside.contains_key(&key),
                // Those of identity columns aren't objects of their own.
                false => object.kind == ObjectKind::Sequence && self.keeps_counting(new),
            };
            // A renamed schema took it along already, or the table it
            // belongs to.
            let mut now = object.clone();
            now.name.schema = names.schema(&object.name.schema);
            let sequence = self.before.schema(&object.name.schema);
            let sequence = sequence.and_then(|schema| schema.sequence(&object.name.name));
            let owner = sequence.and_then(|sequence| sequence.owned_by.as_ref());
            if let (ObjectKind::Sequence, Some((table, _))) = (object.kind, owner) {
                now.name.schema = names.object(Class::Relation, table).schema;
            }
            if stays && now.name != *new {
                steps.push((now, new.clone()));
            }
        }
        steps.sort_by_key(|(object, _)| object.kind == ObjectKind::Sequence);
        let mut last = Vec::new();
        while !steps.is_empty() {
            let free = steps.iter().position(|(object, new)| {
                let class = Class::of(object.kind);
                !steps.iter().any(|(other, _)| {
                    other.name == *new && Class::of(other.kind) == class && other != object
                })
            });
            match free {
                Some(ix) => {
                    let (object, new) = steps.remove(ix);
                    self.rename_object(&object, &new);
                }
                None => {
                    let (object, new) = steps.remove(0);
                    let mut aside = object.clone();
                    aside.name.name = self.free_name(&object.name, "swap");
                    self.rename_object(&object, &aside.name);
                    last.push((aside, new));
                }
            }
        }
        for (object, new) in last {
            self.rename_object(&object, &new);
        }
        self.rename_columns();
        self.put_aside(|name| !name.ends_with(project::GONE));
        self.rename_labels();
    }

    /// Whether this is the sequence of an identity column before and after.
    fn keeps_counting(&self, name: &ObjectName) -> bool {
        let find = |catalog: &'f Catalog| -> Option<&'f Sequence> {
            catalog.schema(&name.schema)?.sequence(&name.name)
        };
        let (Some(old), Some(new)) = (find(self.from), find(self.to)) else {
            return false;
        };
        let stays = old
            .owned_by
            .as_ref()
            .is_some_and(|(table, _)| self.stays(&(Class::Relation, table.clone(), String::new())));
        old.identity && new.identity && stays
    }

    fn put_aside(&mut self, which: impl Fn(&str) -> bool) {
        let mut aside: Vec<_> = self.fates.aside.iter().collect();
        aside.retain(|((_, name, _), _)| which(&name.name));
        aside.sort();
        for ((_, name, _), aside) in aside {
            let kind = self.type_kind(name);
            self.writer.object = ObjectRef::new(ObjectKind::Type(kind), name.clone());
            let word = objects::type_word(kind);
            let now = name.name.strip_suffix(project::GONE).unwrap_or(&name.name);
            let now = qualified(&ObjectName::new(name.schema.clone(), now));
            let new = id(aside);
            self.writer
                .write(Stage::Rename, format!("ALTER {word} {now} RENAME TO {new}"));
            if kind == DataTypeKind::Range {
                self.put_range_aside(name, &now, aside);
            }
        }
    }

    /// A range type comes with functions and another type, and all of their
    /// names have to be free.
    fn put_range_aside(&mut self, name: &ObjectName, now: &str, aside: &str) {
        let schema = self.from.schema(&name.schema);
        let found = schema.and_then(|schema| schema.data_type(&name.name));
        let part = |start: &str| {
            let mut parts = found?.parts.iter();
            parts.find_map(|part| part.strip_prefix(start))
        };
        let mut statements = Vec::new();
        if let Some(subtype) = part("SUBTYPE = ") {
            let new = id(aside);
            for arguments in [
                format!("{subtype}, {subtype}"),
                format!("{subtype}, {subtype}, text"),
            ] {
                statements.push(format!("ALTER FUNCTION {now}({arguments}) RENAME TO {new}"));
            }
        }
        if let Some(several) = part("MULTIRANGE_TYPE_NAME = ") {
            let new = id(&format!("{aside}_multirange"));
            statements.push(format!("ALTER TYPE {several} RENAME TO {new}"));
            statements.push(format!("ALTER FUNCTION {several}() RENAME TO {new}"));
        }
        for statement in statements {
            self.writer.write(Stage::Rename, statement);
        }
    }

    fn type_kind(&self, name: &ObjectName) -> DataTypeKind {
        let schema = self.from.schema(&name.schema);
        let found = schema.and_then(|schema| schema.data_type(&name.name));
        found.map_or(DataTypeKind::Base, |found| found.kind)
    }

    fn free_name(&self, name: &ObjectName, label: &str) -> String {
        free_name(&[self.from, self.to, self.before], name, label)
    }

    fn rename_object(&mut self, object: &ObjectRef, new: &ObjectName) {
        let word = match object.kind {
            ObjectKind::Relation(kind) => relation_word(kind),
            ObjectKind::Routine(kind) => routine_word(kind),
            ObjectKind::Type(kind) => objects::type_word(kind),
            _ => "SEQUENCE",
        };
        let signature = match (object.kind, &object.detail) {
            (ObjectKind::Routine(_), Some(signature)) => format!("({signature})"),
            _ => String::new(),
        };
        let mut renamed = object.clone();
        renamed.name = new.clone();
        self.writer.object = renamed;
        let mut at = object.name.clone();
        if at.name != new.name {
            let target = format!("{word} {}{signature}", qualified(&at));
            let to = id(&new.name);
            self.writer
                .write(Stage::Rename, format!("ALTER {target} RENAME TO {to}"));
            at.name.clone_from(&new.name);
        }
        if at.schema != new.schema {
            let target = format!("{word} {}{signature}", qualified(&at));
            let to = id(&new.schema);
            self.writer
                .write(Stage::Rename, format!("ALTER {target} SET SCHEMA {to}"));
        }
    }

    fn rename_columns(&mut self) {
        let mut renamed: HashMap<ObjectName, Vec<(String, String)>> = HashMap::new();
        for ((table, new), old) in &self.old.columns {
            let is_type = self
                .from
                .schema(&table.schema)
                .is_some_and(|schema| schema.data_type(&table.name).is_some());
            let class = if is_type {
                Class::Type
            } else {
                Class::Relation
            };
            let gone = self.fates.is_dropped_early(table, new);
            if self.stays(&(class, table.clone(), String::new())) && !gone {
                let columns = renamed.entry(table.clone()).or_default();
                columns.push((old.clone(), new.clone()));
            }
        }
        let mut renamed: Vec<_> = renamed.into_iter().collect();
        renamed.sort();
        for (table, mut columns) in renamed {
            columns.sort();
            let relation = self.from.relation(&table);
            let (target, word, end) = match relation {
                // The table it inherits the column from passes the name on.
                Some(relation) => {
                    columns.retain(|(_, new)| {
                        relation.column(new).is_none_or(|column| !column.inherited)
                    });
                    let kind = ObjectKind::Relation(relation.kind);
                    self.writer.object = ObjectRef::new(kind, table.clone());
                    (relation_word(relation.kind), "COLUMN", "")
                }
                None => {
                    let kind = ObjectKind::Type(DataTypeKind::Composite);
                    self.writer.object = ObjectRef::new(kind, table.clone());
                    ("TYPE", "ATTRIBUTE", " CASCADE")
                }
            };
            let target = format!("{target} {}", qualified(&table));
            for (old, new) in free_order(columns, |old| format!("{}_swap", cut(old, 50))) {
                let (old, new) = (id(&old), id(&new));
                self.writer.write(
                    Stage::Rename,
                    format!("ALTER {target} RENAME {word} {old} TO {new}{end}"),
                );
            }
        }
    }

    /// Creates what is new, and changes what is not.
    fn contents(&mut self) {
        let from: HashMap<Key, Node<'f>> = self
            .from_nodes
            .iter()
            .map(|node| (key(node), *node))
            .collect();
        let mut created = Vec::new();
        for node in self.to_nodes {
            let key = key(node);
            // What isn't compared was taken over from the old state.
            self.writer.options = match from.contains_key(&key) {
                true => Options::default(),
                false => self.options.include,
            };
            let known = from.get(&key).filter(|_| self.stays(&key));
            match (known, *node) {
                (Some(Node::Type(_, old)), Node::Type(schema, new)) => {
                    self.change_type(schema, old, new);
                }
                (Some(Node::Sequence(_, old)), Node::Sequence(schema, new)) => {
                    self.change_sequence(schema, old, new);
                }
                (Some(Node::Routine(_, old)), Node::Routine(schema, new)) => {
                    self.change_routine(schema, old, new);
                }
                (Some(Node::Relation(_, old)), Node::Relation(schema, new)) => {
                    self.change_relation(schema, old, new);
                }
                (_, Node::Relation(schema, new)) => {
                    self.new_relation(schema, new);
                    created.push((schema, new));
                }
                (_, Node::Sequence(schema, new)) => self.new_sequence(schema, new),
                (_, node) => self.writer.node(node),
            }
        }
        self.writer.options = self.options.include;
        self.writer.all_indexes(created);
    }

    fn new_relation(&mut self, schema: &'a Schema, relation: &'a Relation) {
        let name = name_of(schema, relation);
        let is_there = |target: &ObjectName| {
            // Of a table that wasn't read, nothing is known to change.
            let is_unknown = |catalog: &Catalog| catalog.relation(target).is_none();
            *target == name || is_unknown(self.from) && is_unknown(self.to) || {
                let key = (Class::Relation, target.clone(), String::new());
                self.from.relation(target).is_some() && self.stays(&key)
            }
        };
        let keys_stay = relation
            .foreign_keys
            .iter()
            .all(|key| is_there(&key.references) && !self.fates.is_key_new(&key.references));
        if keys_stay {
            self.writer.inline_keys.insert(name);
        }
        self.writer.relation(schema, relation);
    }

    fn finish(self) -> Plan {
        let to = self.to;
        let texts = &self.options.texts;
        // The server looks into the text of SQL functions, which can use what
        // is only created later. What somebody wrote is worth looking at.
        let is_open = |step: &Step| {
            let object = &step.object;
            let schema = to.schema(&object.name.schema);
            let signature = object.detail.as_deref().unwrap_or_default();
            matches!(object.kind, ObjectKind::Routine(_))
                && step.sql.starts_with("CREATE ")
                && !texts.iter().any(|(text, _)| text == object)
                && schema
                    .and_then(|schema| schema.routine(object.kind, &object.name.name, signature))
                    .is_some_and(|routine| routine.language == "sql")
        };
        let mut plan = self.writer.plan();
        let several = plan.steps.len() > 1;
        for group in plan.transactions().into_iter().rev() {
            let open = plan.steps[group.clone()]
                .iter()
                .find(|step| several && is_open(&step.step));
            if let Some(step) = open {
                let object = step.step.object.clone();
                let sql = "SET LOCAL check_function_bodies = off";
                plan.steps.insert(group.start, PlanStep::new(object, sql));
            }
        }
        for step in plan.steps.iter_mut().filter(|step| step.alone) {
            step.warnings.push(Warning::OutsideTransaction);
        }
        plan
    }
}

/// Puts renames in an order in which no name is taken yet. Where names go
/// round in a circle, one gets another name for a while.
fn free_order(
    mut pairs: Vec<(String, String)>,
    aside: impl Fn(&str) -> String,
) -> Vec<(String, String)> {
    let (mut order, mut last) = (Vec::new(), Vec::new());
    while !pairs.is_empty() {
        let free = pairs
            .iter()
            .position(|(_, new)| !pairs.iter().any(|(old, _)| old == new));
        match free {
            Some(ix) => order.push(pairs.remove(ix)),
            None => {
                let (old, new) = pairs.remove(0);
                let aside = aside(&old);
                last.push((aside.clone(), new));
                order.push((old, aside));
            }
        }
    }
    order.extend(last);
    order
}

/// The start of a name, never half a letter.
fn cut(text: &str, length: usize) -> &str {
    &text[..text.floor_char_boundary(length)]
}

/// `name_label`, or with a number, so that nothing has that name.
fn free_name(catalogs: &[&Catalog], name: &ObjectName, label: &str) -> String {
    let base = name.name.strip_suffix(project::GONE).unwrap_or(&name.name);
    let base = format!("{}_{label}", cut(base, 50));
    let is_taken = |name_: &str| {
        catalogs.iter().any(|catalog| {
            catalog.schema(&name.schema).is_some_and(|schema| {
                schema.relation(name_).is_some()
                    || schema.data_type(name_).is_some()
                    || schema.sequence(name_).is_some()
                    || schema.routines.iter().any(|routine| routine.name == name_)
            })
        })
    };
    let mut free = base.clone();
    let mut number = 1;
    while is_taken(&free) {
        number += 1;
        free = format!("{base}{number}");
    }
    free
}

/// Two lists of parts of a table, put together.
struct Pairs<'x, T> {
    /// The same on both sides, though maybe under another name.
    kept: Vec<(&'x T, &'x T)>,
    gone: Vec<&'x T>,
    new: Vec<&'x T>,
}

fn pairs<'x, T>(
    from: Vec<&'x T>,
    to: Vec<&'x T>,
    name: impl Fn(&T) -> &str,
    same: impl Fn(&T, &T) -> bool,
    is_remade: impl Fn(&T) -> bool,
) -> Pairs<'x, T> {
    let mut pairs = Pairs {
        kept: Vec::new(),
        gone: Vec::new(),
        new: Vec::new(),
    };
    let all: HashSet<&str> = from.iter().map(|part| name(part)).collect();
    let (mut left, mut right): (Vec<_>, Vec<_>) = (Vec::new(), to);
    for old in from {
        let at = right
            .iter()
            .position(|new| name(new) == name(old) && same(old, new) && !is_remade(old));
        match at {
            Some(at) => pairs.kept.push((old, right.remove(at))),
            None => left.push(old),
        }
    }
    for old in left {
        let at = right.iter().position(|new| {
            // One that takes the name of another has to wait until that is
            // gone, so both are made again. Nor can a name be taken away.
            !name(new).is_empty() && !all.contains(name(new)) && same(old, new) && !is_remade(old)
        });
        match at {
            Some(at) => pairs.kept.push((old, right.remove(at))),
            None => pairs.gone.push(old),
        }
    }
    pairs.new = right;
    pairs
}
