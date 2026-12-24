//! What differs between two catalogs, object by object.
//!
//! `now` is the side that would change, `wanted` is what it should be like.
//! Both can hold any schemas. [`SchemaPair`] says which belong together, and
//! from then on everything goes by the names of `now`.

mod choose;
mod lines;
mod parts;
pub(super) mod respell;
mod suggest;

use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{
    Dialect, ServerInfo,
    catalog::*,
    ddl::{DdlWriter, Features, Options, Renames},
};

pub use choose::{Chosen, Migration, Reason};
pub use lines::{Line, LineKind, Piece, side_by_side};
pub use parts::PartDiff;
pub use suggest::Suggestion;

/// A schema and the one it is compared with. `None` if one side has none, so
/// that it is created or dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaPair {
    pub now: Option<String>,
    pub wanted: Option<String>,
}

impl SchemaPair {
    pub fn new(now: impl Into<String>, wanted: impl Into<String>) -> Self {
        Self {
            now: Some(now.into()),
            wanted: Some(wanted.into()),
        }
    }

    /// Pairs all schemas of the user's by their names.
    pub fn by_name(now: &Catalog, wanted: &Catalog) -> Vec<Self> {
        let names = |catalog: &Catalog| -> Vec<String> {
            let schemas = catalog.schemas.iter();
            let schemas = schemas.filter(|s| !s.system && s.extension.is_none() && s.loaded);
            schemas.map(|schema| schema.name.clone()).collect()
        };
        let (mine, theirs) = (names(now), names(wanted));
        let mut pairs: Vec<_> = mine
            .iter()
            .map(|name| Self {
                now: Some(name.clone()),
                wanted: theirs.contains(name).then(|| name.clone()),
            })
            .collect();
        let new = theirs.into_iter().filter(|name| !mine.contains(name));
        pairs.extend(new.map(|name| Self {
            now: None,
            wanted: Some(name),
        }));
        pairs
    }

    /// Leaves out what only one side has, for databases that can't create or
    /// drop a schema. Says what that is.
    pub fn keep_possible(pairs: &mut Vec<Self>, dialect: &dyn Dialect) -> Vec<String> {
        if dialect.ddl().is_none_or(|ddl| ddl.features().schemas) {
            return Vec::new();
        }
        let mut notes = Vec::new();
        pairs.retain(|pair| {
            let (name, place) = match (&pair.now, &pair.wanted) {
                (Some(name), None) => (name, "the side to change"),
                (None, Some(name)) => (name, "the other side"),
                _ => return true,
            };
            notes.push(format!("Only {place} has {name}, so it isn't compared."));
            false
        });
        notes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Only what is wanted has it, so it would be created.
    Missing,
    /// Only what is there has it, so it would be dropped.
    Extra,
    Different,
    Same,
}

/// One object on both sides.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// By the name it has afterwards.
    pub object: ObjectRef,
    /// What it is called now, if that is something else. An object that goes
    /// has another name in `object` if something else takes its own.
    pub was: Option<ObjectName>,
    pub state: State,
    /// What differs inside of it.
    pub parts: Vec<PartDiff>,
    /// What isn't the same but can't or needn't be changed.
    pub notes: Vec<&'static str>,
}

/// Two catalogs, compared.
#[derive(Clone)]
pub struct SchemaDiff {
    /// As it is, with nothing but the compared schemas.
    now: Catalog,
    /// The same after `renames`.
    renamed: Catalog,
    /// As it should be, under the names of `now`.
    wanted: Catalog,
    renames: Renames,
    include: Options,
    items: Vec<Item>,
    ddl: Option<&'static dyn DdlWriter>,
    /// Both servers write definitions in the same way.
    is_same_kind: bool,
    /// `wanted` has the owners of `now`, as definitions hold them.
    keeps_owners: bool,
}

impl Item {
    /// Whether it, or a part of it, only gets another name.
    pub fn is_renamed(&self) -> bool {
        self.was.is_some() || self.parts.iter().any(|part| part.was.is_some())
    }
}

/// What the writers put behind the name of something whose name is taken over
/// by something else.
const GONE: &str = " (gone)";

/// Tells objects apart. Kinds that share their names share a letter.
type Key = (char, ObjectName, String);

fn key_of(object: &ObjectRef) -> Key {
    let class = match object.kind {
        ObjectKind::Schema => 's',
        ObjectKind::Type(_) => 't',
        ObjectKind::Routine(RoutineKind::Procedure) => 'p',
        ObjectKind::Routine(_) => 'f',
        ObjectKind::Event => 'e',
        ObjectKind::Extension => 'x',
        _ => 'r',
    };
    let detail = match object.kind {
        ObjectKind::Routine(_) => object.detail.clone().unwrap_or_default(),
        _ => String::new(),
    };
    (class, object.name.clone(), detail)
}

/// An object of a catalog.
#[derive(Clone, Copy, PartialEq)]
enum Entry<'a> {
    Schema(&'a Schema),
    Relation(&'a Relation),
    Routine(&'a Routine),
    Sequence(&'a Sequence),
    Type(&'a DataType),
    Event(&'a Event),
    Extension(&'a Extension),
}

impl Entry<'_> {
    /// The table it is a partition of, or those it inherits from.
    fn parents(&self) -> Vec<Key> {
        let Self::Relation(table) = self else {
            return Vec::new();
        };
        let parents = table.inherits.iter();
        let parents = parents.chain(table.partition_of.iter().map(|p| &p.parent));
        let parents = parents.map(|name| ('r', name.clone(), String::new()));
        parents.collect()
    }

    /// What has to be there before it.
    fn needs(&self) -> Vec<ObjectRef> {
        let relation = |name: &ObjectName| {
            ObjectRef::new(ObjectKind::Relation(RelationKind::Table), name.clone())
        };
        match self {
            Self::Relation(table) => {
                let parents = table.inherits.iter();
                let parents = parents.chain(table.partition_of.iter().map(|p| &p.parent));
                let others = table.foreign_keys.iter().map(|key| &key.references);
                let triggers = table
                    .triggers
                    .iter()
                    .filter(|t| !t.function.name.is_empty());
                let functions = triggers.map(|trigger| {
                    let kind = ObjectKind::Routine(RoutineKind::Function);
                    ObjectRef::new(kind, trigger.function.clone()).with_detail("")
                });
                let mut all: Vec<_> = parents.chain(others).map(relation).collect();
                all.extend(functions);
                all.extend(table.depends_on.iter().cloned());
                all
            }
            Self::Routine(routine) => routine.depends_on.clone(),
            Self::Type(data_type) => data_type.depends_on.clone(),
            Self::Sequence(sequence) => {
                let owner = sequence.owned_by.iter();
                owner.map(|(table, _)| relation(table)).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// A sequence that belongs to a column goes along with its table.
fn is_owned(catalog: &Catalog, sequence: &Sequence) -> bool {
    let owner = sequence.owned_by.as_ref();
    owner.is_some_and(|(table, _)| catalog.relation(table).is_some())
}

/// Every object of the user's, without those that are part of another one.
fn entries(catalog: &Catalog) -> BTreeMap<Key, (ObjectRef, Entry<'_>)> {
    let mut found = BTreeMap::new();
    let mut add = |object: ObjectRef, entry| {
        found.insert(key_of(&object), (object, entry));
    };
    for schema in &catalog.schemas {
        let own = |extension: &Option<String>| extension.is_none();
        let name = |name: &str| ObjectName::new(schema.name.clone(), name);
        add(
            ObjectRef::schema(schema.name.clone()),
            Entry::Schema(schema),
        );
        for item in schema.relations.iter().filter(|r| own(&r.extension)) {
            let kind = ObjectKind::Relation(item.kind);
            add(
                ObjectRef::new(kind, name(&item.name)),
                Entry::Relation(item),
            );
        }
        for item in schema.routines.iter().filter(|r| own(&r.extension)) {
            let object = ObjectRef::new(ObjectKind::Routine(item.kind), name(&item.name));
            add(
                object.with_detail(item.signature.clone()),
                Entry::Routine(item),
            );
        }
        for item in schema.sequences.iter().filter(|s| own(&s.extension)) {
            if !is_owned(catalog, item) {
                let object = ObjectRef::new(ObjectKind::Sequence, name(&item.name));
                add(object, Entry::Sequence(item));
            }
        }
        for item in schema.types.iter().filter(|t| own(&t.extension)) {
            let kind = ObjectKind::Type(item.kind);
            add(ObjectRef::new(kind, name(&item.name)), Entry::Type(item));
        }
        for item in &schema.events {
            add(
                ObjectRef::new(ObjectKind::Event, name(&item.name)),
                Entry::Event(item),
            );
        }
    }
    for item in catalog.server.iter().flat_map(|server| &server.extensions) {
        let object = ObjectRef::server(ObjectKind::Extension, item.name.clone());
        add(object, Entry::Extension(item));
    }
    found
}

/// The pairs whose old name is there and whose new one is free, or becomes so
/// by the others. Names that go round in a circle can't be told from ones that
/// have done so, and are left out as well.
fn possible<T: Clone + PartialEq>(pairs: &[(T, T)], is_there: impl Fn(&T) -> bool) -> Vec<bool> {
    let mut found = vec![false; pairs.len()];
    loop {
        let mut has_more = false;
        for (ix, (old, new)) in pairs.iter().enumerate() {
            let is_free = |name: &T| {
                let mut others = pairs.iter().zip(&found);
                !is_there(name) || others.any(|((other, _), found)| *found && other == name)
            };
            if !found[ix] && old != new && is_there(old) && is_free(new) {
                found[ix] = true;
                has_more = true;
            }
        }
        if !has_more {
            return found;
        }
    }
}

fn still_to_do(now: &Catalog, mut renames: Renames) -> Renames {
    let there = entries(now);
    let objects = renames.objects.iter();
    let objects: Vec<_> = objects
        .map(|(old, new)| {
            let renamed = ObjectRef {
                name: new.clone(),
                ..old.clone()
            };
            (key_of(old), key_of(&renamed))
        })
        .collect();
    let mut found = possible(&objects, |key| there.contains_key(key)).into_iter();
    renames.objects.retain(|_| found.next() == Some(true));

    let data_type = |name: &ObjectName| now.schema(&name.schema)?.data_type(&name.name);
    let part = |(of, old, new): &(ObjectName, String, String)| {
        ((of.clone(), old.clone()), (of.clone(), new.clone()))
    };
    let columns: Vec<_> = renames.columns.iter().map(part).collect();
    let mut found = possible(&columns, |(of, name)| match now.relation(of) {
        Some(table) => table.column(name).is_some(),
        None => data_type(of).is_some_and(|t| t.fields.iter().any(|field| field.name == *name)),
    })
    .into_iter();
    renames.columns.retain(|_| found.next() == Some(true));
    let labels: Vec<_> = renames.labels.iter().map(part).collect();
    let mut found = possible(&labels, |(of, name)| {
        data_type(of).is_some_and(|data_type| data_type.labels.contains(name))
    })
    .into_iter();
    renames.labels.retain(|_| found.next() == Some(true));
    renames
}

impl SchemaDiff {
    /// Compares the schemas of `pairs`. `include` says whether owners,
    /// privileges, and comments count.
    ///
    /// Both catalogs have to be read with
    /// [`definitions`](crate::catalog::Introspect::definitions). Extensions
    /// are compared if both have [`Catalog::server`].
    ///
    /// The servers are the one that changes and the one that `wanted` is from.
    pub fn new(
        now: &Catalog,
        wanted: &Catalog,
        pairs: &[SchemaPair],
        include: Options,
        renames: Renames,
        dialect: &'static dyn Dialect,
        (server, other): (&ServerInfo, &ServerInfo),
    ) -> Self {
        let has_server = now.server.is_some() && wanted.server.is_some();
        let pick = |catalog: &Catalog, names: Vec<&String>| Catalog {
            schemas: names
                .iter()
                .filter_map(|name| catalog.schema(name).cloned())
                .collect(),
            server: catalog.server.clone().filter(|_| has_server),
        };
        let now = sorted(pick(
            now,
            pairs.iter().filter_map(|p| p.now.as_ref()).collect(),
        ));
        let wanted = pick(
            wanted,
            pairs.iter().filter_map(|p| p.wanted.as_ref()).collect(),
        );
        let names: Vec<_> = pairs
            .iter()
            .filter_map(|pair| Some((pair.wanted.clone()?, pair.now.clone()?)))
            .filter(|(wanted, now)| wanted != now)
            .collect();
        let mut wanted = sorted(respell::schemas(&wanted, &names, dialect));
        only_extensions(&now, &mut wanted);
        let mut diff = Self {
            renamed: now.clone(),
            now,
            wanted,
            renames: Renames::default(),
            include,
            items: Vec::new(),
            ddl: dialect.ddl_for(server),
            keeps_owners: false,
            is_same_kind: dialect.is_same_ddl(server, other),
        };
        diff.set_renames(renames);
        diff
    }

    /// Compares again, with these taken for the same objects under new names.
    /// The names are those of the side that changes.
    ///
    /// Those that have happened already are left out. A comparison may be
    /// repeated, and must not take what has got its new name for something
    /// that stands in its way.
    pub fn set_renames(&mut self, renames: Renames) {
        let renames = still_to_do(&self.now, renames);
        self.renamed = match self.writer() {
            Some(ddl) if !renames.is_empty() => sorted(ddl.rename(&self.now, &renames)),
            _ => self.now.clone(),
        };
        if !self.include.owners
            && let Some(ddl) = self.writer()
            && let Some(wanted) = ddl.keep_owners(&self.renamed, &self.wanted)
        {
            self.wanted = wanted;
            self.keeps_owners = true;
        }
        self.renames = renames;
        self.items = self.compare();
    }

    pub fn renames(&self) -> &Renames {
        &self.renames
    }

    /// Everything on either side, sorted by schema, kind, and name.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn item(&self, object: &ObjectRef) -> Option<&Item> {
        let key = key_of(object);
        self.items.iter().find(|item| key_of(&item.object) == key)
    }

    pub fn is_same(&self) -> bool {
        self.items.iter().all(|item| item.state == State::Same)
    }

    /// Whether a script can be written for this database.
    pub fn can_migrate(&self) -> bool {
        self.is_same_kind && self.writer().is_some_and(DdlWriter::can_alter)
    }

    /// The statements that create an object as it is, and as it should be.
    /// One of them is empty if that side doesn't have it.
    pub fn definitions(&self, object: &ObjectRef) -> (String, String) {
        let write = |catalog: &Catalog| {
            let entries = entries(catalog);
            let found = entries.get(&key_of(object));
            let Some((object, entry)) = found else {
                return String::new();
            };
            if let Entry::Schema(schema) = entry {
                // Not with all that is in it.
                let mut catalog = Catalog::default();
                catalog.schemas.push(Arc::new(shell(schema)));
                return self.text(&catalog, object);
            }
            self.text(catalog, object)
        };
        (write(&self.renamed), write(&self.wanted))
    }

    fn text(&self, catalog: &Catalog, object: &ObjectRef) -> String {
        let script = self
            .writer()
            .and_then(|ddl| ddl.create(catalog, object, self.include));
        script.map(|script| script.to_string()).unwrap_or_default()
    }

    fn writer(&self) -> Option<&'static dyn DdlWriter> {
        self.ddl
    }

    fn features(&self) -> Features {
        self.writer().map(DdlWriter::features).unwrap_or_default()
    }

    fn compare(&self) -> Vec<Item> {
        let now = entries(&self.renamed);
        let wanted = entries(&self.wanted);
        let mut items = Vec::new();
        for (key, (object, new)) in &wanted {
            let Some((_, old)) = now.get(key) else {
                items.push(Item {
                    object: object.clone(),
                    was: None,
                    state: State::Missing,
                    parts: Vec::new(),
                    notes: Vec::new(),
                });
                continue;
            };
            let (mut parts, notes) = parts::compare(
                (*old, &owned(&self.renamed, object)),
                (*new, &owned(&self.wanted, object)),
                self.include,
                self.writer().map(|ddl| ddl as &dyn DdlWriter),
            );
            self.name_parts(object, &mut parts);
            let state = match parts.is_empty() {
                true => State::Same,
                false => State::Different,
            };
            items.push(Item {
                object: object.clone(),
                was: self.old_name(object),
                state: match self.old_name(object) {
                    // Another name is a difference of its own.
                    Some(_) => State::Different,
                    None => state,
                },
                parts,
                notes,
            });
        }
        for (key, (object, _)) in &now {
            if !wanted.contains_key(key) {
                items.push(Item {
                    object: object.clone(),
                    was: self.old_name(object),
                    state: State::Extra,
                    parts: Vec::new(),
                    notes: Vec::new(),
                });
            }
        }
        items.sort_by(|a, b| order(&a.object).cmp(&order(&b.object)));
        items
    }

    /// Adds the columns and labels that have another name now.
    fn name_parts(&self, object: &ObjectRef, parts: &mut Vec<PartDiff>) {
        for part in parts.iter_mut() {
            if let Some(name) = part.name.strip_suffix(GONE) {
                part.name = name.to_owned();
            }
        }
        let old = self.old_name(object);
        let old = old.unwrap_or_else(|| object.name.clone());
        let columns = self.renames.columns.iter();
        let columns = columns.map(|part| (ObjectKind::Column, part));
        let labels = self.renames.labels.iter();
        let labels = labels.map(|part| (object.kind, part));
        for (kind, (of, was, is)) in columns.chain(labels) {
            if *of != old || was == is {
                continue;
            }
            let found = parts.iter_mut().find(|part| {
                part.kind == Some(kind) && part.name == *is && part.state == State::Different
            });
            match found {
                Some(part) => part.was = Some(was.clone()),
                None => parts.push(PartDiff {
                    kind: Some(kind),
                    name: is.clone(),
                    was: Some(was.clone()),
                    state: State::Different,
                    now: was.clone(),
                    wanted: is.clone(),
                }),
            }
        }
    }

    fn old_name(&self, object: &ObjectRef) -> Option<ObjectName> {
        if let Some(name) = object.name.name.strip_suffix(GONE) {
            return Some(ObjectName::new(object.name.schema.clone(), name));
        }
        let mut renames = self.renames.objects.iter();
        let found = renames.find(|(old, new)| {
            let renamed = ObjectRef {
                name: new.clone(),
                ..old.clone()
            };
            old.name != *new && key_of(&renamed) == key_of(object)
        });
        found.map(|(old, _)| old.name.clone())
    }
}

/// The sequences that belong to a table.
fn owned<'a>(catalog: &'a Catalog, object: &ObjectRef) -> Vec<&'a Sequence> {
    if !matches!(object.kind, ObjectKind::Relation(_)) {
        return Vec::new();
    }
    let sequences = catalog.schemas.iter().flat_map(|schema| &schema.sequences);
    let of_it = |sequence: &&Sequence| {
        let owner = sequence.owned_by.as_ref();
        owner.is_some_and(|(table, _)| *table == object.name)
    };
    sequences.filter(of_it).collect()
}

/// Schemas first, then what others need, then the rest.
fn order(object: &ObjectRef) -> (bool, &str, u8, &str, Option<&str>) {
    let kind = match object.kind {
        ObjectKind::Schema => 0,
        ObjectKind::Type(_) => 1,
        ObjectKind::Sequence => 2,
        ObjectKind::Relation(RelationKind::View | RelationKind::MaterializedView) => 4,
        ObjectKind::Relation(_) => 3,
        ObjectKind::Routine(_) => 5,
        _ => 6,
    };
    (
        object.kind == ObjectKind::Extension,
        &object.name.schema,
        kind,
        &object.name.name,
        object.detail.as_deref(),
    )
}

/// A schema without what is in it.
fn shell(schema: &Schema) -> Schema {
    Schema {
        relations: Vec::new(),
        routines: Vec::new(),
        sequences: Vec::new(),
        types: Vec::new(),
        events: Vec::new(),
        ..schema.clone()
    }
}

/// Finding things by name relies on the order.
fn sorted(mut catalog: Catalog) -> Catalog {
    catalog.schemas.sort_by(|a, b| a.name.cmp(&b.name));
    for schema in &mut catalog.schemas {
        let schema = Arc::make_mut(schema);
        schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
        schema.sequences.sort_by(|a, b| a.name.cmp(&b.name));
        schema.types.sort_by(|a, b| a.name.cmp(&b.name));
        schema.events.sort_by(|a, b| a.name.cmp(&b.name));
        let key = |r: &Routine| (r.name.clone(), r.signature.clone());
        schema.routines.sort_by_key(key);
    }
    catalog
}

/// Roles and databases belong to the whole server, and publications and other
/// servers are about more than one database, so they stay as they are.
fn only_extensions(now: &Catalog, wanted: &mut Catalog) {
    if let (Some(now), Some(server)) = (&now.server, &mut wanted.server) {
        *server = Arc::new(ServerObjects {
            extensions: server.extensions.clone(),
            ..(**now).clone()
        });
    }
}

#[cfg(test)]
mod tests;
