//! Some of the differences, with what they need, as a script.

use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    sync::Arc,
};

use super::{Entry, GONE, Item, Key, SchemaDiff, State, entries, key_of, owned, shell, sorted};
use crate::{
    catalog::*,
    ddl::{Change, ChangeOptions, Options, Plan, Renames, Warning},
};

/// Differences to be made, and those that have to come along.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    /// In the order of [`SchemaDiff::items`].
    pub objects: Vec<ObjectRef>,
    /// Which of them nobody asked for, and why they are there.
    pub drawn_in: Vec<(ObjectRef, Reason)>,
}

/// Why an object has to change as well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// This one wouldn't work without it.
    NeededBy(ObjectRef),
    /// It uses something that this one loses.
    Uses(ObjectRef),
}

/// Reads as the rest of a sentence about the object.
impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NeededBy(object) => write!(f, "needed by {}", object.short_name()),
            Self::Uses(object) => write!(f, "uses {}", object.short_name()),
        }
    }
}

/// The way there, and the way back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Migration {
    pub plan: Plan,
    /// Turns the result into what was there before, as far as definitions go.
    pub back: Plan,
    /// What the way back can't bring back.
    pub lost: Vec<String>,
}

/// What two states of an object have that others could rely on: columns and
/// their types, keys, and labels.
fn offers(entry: &Entry) -> HashSet<String> {
    let mut found = HashSet::new();
    match entry {
        Entry::Relation(relation) => {
            found.insert(format!("kind {:?}", relation.kind));
            for column in &relation.columns {
                found.insert(format!("column {} {}", column.name, column.type_name));
            }
            let is_key = |kind| matches!(kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique);
            for key in relation.constraints.iter().filter(|c| is_key(c.kind)) {
                found.insert(format!("key {:?}", key.columns));
            }
            for index in relation.indexes.iter().filter(|index| index.unique) {
                found.insert(format!("index {:?}", index.columns));
            }
            found.insert(format!("partitions {:?}", relation.partition_key));
        }
        Entry::Type(data_type) => {
            found.insert(format!("kind {:?}", data_type.kind));
            found.extend(
                data_type
                    .labels
                    .iter()
                    .map(|label| format!("label {label}")),
            );
            for field in &data_type.fields {
                found.insert(format!("field {} {}", field.name, field.type_name));
            }
            if let Some(domain) = &data_type.domain {
                found.insert(format!("domain {}", domain.base_type));
            }
        }
        Entry::Routine(routine) => {
            found.insert(format!("result {:?}", routine.returns));
            found.insert(format!("arguments {}", routine.arguments));
        }
        _ => {}
    }
    found
}

/// Whether something that uses an object would notice what the object loses. A
/// foreign key only needs its columns and the key on them, and a table that is
/// drawn in for nothing could be one that goes, with all of its rows.
fn notices(user: &Entry, key: &Key, old: &Entry, new: Option<&Entry>) -> bool {
    let Some(new) = new else { return true };
    let lost = &offers(old) - &offers(new);
    if lost.is_empty() {
        return false;
    }
    let (Entry::Relation(user), Entry::Relation(old)) = (user, old) else {
        return true;
    };
    let is_more = |lost: &String| lost.starts_with("kind ") || lost.starts_with("partitions ");
    let uses_it = user.depends_on.iter().any(|need| key_of(need) == *key);
    if uses_it || user.kind != RelationKind::Table || lost.iter().any(is_more) {
        return true;
    }
    let mut keys = user.foreign_keys.iter().filter(|k| k.references == key.1);
    keys.any(|foreign| {
        let columns = match (foreign.referenced_columns.as_slice(), old.primary_key()) {
            ([], Some(primary)) => &primary.columns,
            _ => &foreign.referenced_columns,
        };
        let is_needed = |name: &str| columns.iter().any(|c| c.eq_ignore_ascii_case(name));
        let is_lost = |what: String| lost.contains(&what);
        let loses_column = old.columns.iter().any(|column| {
            is_needed(&column.name)
                && is_lost(format!("column {} {}", column.name, column.type_name))
        });
        let mut constraints = old.constraints.iter();
        let mut indexes = old.indexes.iter();
        loses_column
            || columns.is_empty()
            || constraints.any(|c| {
                c.columns.iter().all(|name| is_needed(name))
                    && is_lost(format!("key {:?}", c.columns))
            })
            || indexes.any(|index| {
                index.columns.iter().flatten().all(|name| is_needed(name))
                    && is_lost(format!("index {:?}", index.columns))
            })
    })
}

impl SchemaDiff {
    /// Adds what the chosen objects can't do without. Objects that are the
    /// same on both sides are left out.
    pub fn choose(&self, objects: &[ObjectRef]) -> Chosen {
        let (now, wanted) = (entries(&self.renamed), entries(&self.wanted));
        let states: BTreeMap<Key, &Item> = self
            .items
            .iter()
            .filter(|item| item.state != State::Same)
            .map(|item| (key_of(&item.object), item))
            .collect();
        // Views only know the name of what they use, and not that it is a
        // function.
        let overloads = self.features().overloads;
        let found_in = |side: &BTreeMap<Key, (ObjectRef, Entry<'_>)>, need: &ObjectRef| {
            let key = key_of(need);
            if overloads || side.contains_key(&key) {
                return key;
            }
            let mut routines = side.keys().filter(|other| other.0 == 'f');
            routines
                .find(|other| other.1 == need.name)
                .cloned()
                .unwrap_or(key)
        };
        let mut users: BTreeMap<Key, Vec<Key>> = BTreeMap::new();
        // A table and its partitions, or those that inherit from it, change
        // together: a column of one is a column of all.
        let mut family: BTreeMap<Key, Vec<Key>> = BTreeMap::new();
        for (key, (_, entry)) in now.iter().chain(&wanted) {
            for parent in entry.parents() {
                family.entry(key.clone()).or_default().push(parent.clone());
                family.entry(parent).or_default().push(key.clone());
            }
        }
        for (key, (_, entry)) in &now {
            for need in entry.needs() {
                users
                    .entry(found_in(&now, &need))
                    .or_default()
                    .push(key.clone());
            }
        }
        // Who has a name now that something else gets.
        let before = entries(&self.now);
        let holders: BTreeMap<Key, &Key> = states
            .iter()
            .filter_map(|(key, item)| {
                let mut object = item.object.clone();
                object.name = item.was.clone()?;
                Some((key_of(&object), key))
            })
            .collect();
        let mut open: Vec<Key> = objects.iter().map(key_of).collect();
        open.retain(|key| states.contains_key(key));
        let mut found: HashSet<Key> = open.iter().cloned().collect();
        let mut drawn: Vec<(Key, Reason)> = Vec::new();
        while let Some(key) = open.pop() {
            let Some(item) = states.get(&key) else {
                continue;
            };
            let mut add = |other: Key, reason: Reason| {
                if other != key && states.contains_key(&other) && found.insert(other.clone()) {
                    drawn.push((other.clone(), reason));
                    open.push(other);
                }
            };
            for other in family.get(&key).into_iter().flatten() {
                add(other.clone(), Reason::NeededBy(item.object.clone()));
            }
            if let Some(holder) = holders.get(&key)
                && before.contains_key(&key)
            {
                add((*holder).clone(), Reason::NeededBy(item.object.clone()));
            }
            let (old, new) = (now.get(&key), wanted.get(&key));
            for other in self.in_the_way(&key, &now, &wanted) {
                add(other, Reason::NeededBy(item.object.clone()));
            }
            if let Some((_, new)) = new {
                let mut needs = new.needs();
                if !item.object.name.schema.is_empty() {
                    needs.push(ObjectRef::schema(item.object.name.schema.clone()));
                }
                for need in needs {
                    let need = found_in(&wanted, &need);
                    let Some(other) = states.get(&need) else {
                        continue;
                    };
                    let gains = match (now.get(&need), wanted.get(&need)) {
                        (Some((_, old)), Some((_, new))) => {
                            other.is_renamed() || !offers(new).is_subset(&offers(old))
                        }
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if gains {
                        add(need, Reason::NeededBy(item.object.clone()));
                    }
                }
                // Its sequences may have been, or become, something else.
                for sequence in owned(&self.wanted, &item.object) {
                    let name = ObjectName::new(item.object.name.schema.clone(), &sequence.name);
                    let sequence = key_of(&ObjectRef::new(ObjectKind::Sequence, name));
                    if now.contains_key(&sequence) {
                        add(sequence, Reason::NeededBy(item.object.clone()));
                    }
                }
            }
            if item.object.kind == ObjectKind::Sequence {
                let of_table = self.renamed.schema(&item.object.name.schema);
                let of_table = of_table.and_then(|schema| schema.sequence(&item.object.name.name));
                if let Some((table, _)) = of_table.and_then(|s| s.owned_by.as_ref()) {
                    let kind = ObjectKind::Relation(RelationKind::Table);
                    let table = key_of(&ObjectRef::new(kind, table.clone()));
                    add(table, Reason::Uses(item.object.clone()));
                }
            }
            let Some((_, old)) = old else { continue };
            if item.object.kind == ObjectKind::Schema && new.is_none() {
                for other in now.values().map(|(object, _)| object) {
                    if other.name.schema == item.object.name.schema {
                        add(key_of(other), Reason::Uses(item.object.clone()));
                    }
                }
            }
            let new = new.map(|(_, new)| new);
            for user in users.get(&key).into_iter().flatten() {
                let entry = now.get(user).map(|(_, entry)| entry);
                if entry.is_none_or(|entry| notices(entry, &key, old, new)) {
                    add(user.clone(), Reason::Uses(item.object.clone()));
                }
            }
        }
        let place = |key: &Key| states.get(key).map(|item| item.object.clone());
        let is_chosen =
            |item: &&Item| item.state != State::Same && found.contains(&key_of(&item.object));
        Chosen {
            objects: self
                .items
                .iter()
                .filter(is_chosen)
                .map(|item| item.object.clone())
                .collect(),
            drawn_in: drawn
                .into_iter()
                .filter_map(|(key, reason)| Some((place(&key)?, reason)))
                .collect(),
        }
    }

    /// The names that change together with these objects.
    fn renames_of(&self, chosen: &HashSet<Key>) -> Renames {
        let mut renames = self.renames.clone();
        let new_name = |name: &ObjectName| {
            let mut objects = self.renames.objects.iter();
            let found = objects.find(|(object, _)| object.name == *name);
            found.map_or_else(|| name.clone(), |(_, new)| new.clone())
        };
        let has = |class: char, name: &ObjectName| {
            chosen.contains(&(class, new_name(name), String::new()))
        };
        renames.objects.retain(|(object, new)| {
            let renamed = ObjectRef {
                name: new.clone(),
                ..object.clone()
            };
            chosen.contains(&key_of(&renamed))
        });
        let of_chosen = |name: &ObjectName| has('r', name) || has('t', name);
        renames.columns.retain(|(name, _, _)| of_chosen(name));
        renames.labels.retain(|(name, _, _)| of_chosen(name));
        renames
    }

    /// What has a name that an object needs for itself, on servers where that
    /// matters: a routine with other arguments, or a table with a key that
    /// goes to another table.
    fn in_the_way(
        &self,
        key: &Key,
        now: &BTreeMap<Key, (ObjectRef, Entry<'_>)>,
        wanted: &BTreeMap<Key, (ObjectRef, Entry<'_>)>,
    ) -> Vec<Key> {
        let features = self.features();
        let of = |side: &BTreeMap<Key, (ObjectRef, Entry<'_>)>, key: &Key| {
            key_names(side.get(key).map(|(_, entry)| entry))
                .into_iter()
                .map(str::to_owned)
                .collect::<HashSet<_>>()
        };
        let is_other_routine = |other: &Key| {
            let is_routine = matches!(key.0, 'f' | 'p') && !features.overloads;
            is_routine && wanted.contains_key(key) && (other.0, &other.1) == (key.0, &key.1)
        };
        let new_names: HashSet<_> = match features.shared_key_names {
            true => &of(wanted, key) - &of(now, key),
            false => HashSet::new(),
        };
        let has_key = |other: &Key| {
            other.1.schema == key.1.schema
                && !new_names.is_disjoint(&(&of(now, other) - &of(wanted, other)))
        };
        let others = now.keys().filter(|other| {
            *other != key && (is_other_routine(other) || (!new_names.is_empty() && has_key(other)))
        });
        others.cloned().collect()
    }

    /// What is there with only the chosen differences made.
    fn mixed(&self, chosen: &HashSet<Key>, renames: &Renames) -> Catalog {
        let base = match self.writer() {
            Some(ddl) if !renames.is_empty() => ddl.rename(&self.now, renames),
            _ => self.now.clone(),
        };
        let mut schemas: BTreeMap<String, Schema> = base
            .schemas
            .iter()
            .map(|schema| (schema.name.clone(), Schema::clone(schema)))
            .collect();
        let (now, wanted) = (entries(&self.renamed), entries(&self.wanted));
        let mut server = base.server.as_deref().cloned();
        for key in chosen {
            let Some((object, old)) = now.get(key) else {
                continue;
            };
            // Without a rename that takes its name over, it still has it.
            let has = |schema: &Schema, name: &str| match old {
                Entry::Routine(_) => schema.routines.iter().any(|r| r.name == name),
                Entry::Type(_) => schema.data_type(name).is_some(),
                Entry::Sequence(_) => schema.sequence(name).is_some(),
                _ => schema.relation(name).is_some(),
            };
            let mut object = object.clone();
            if let Some(name) = object.name.name.strip_suffix(GONE)
                && let Some(schema) = base.schema(&object.name.schema)
                && !has(schema, &object.name.name)
            {
                object.name.name = name.to_owned();
            }
            let (name, detail) = (&object.name.name, object.detail.as_deref());
            if let (Entry::Extension(old), Some(server)) = (old, &mut server) {
                server.extensions.retain(|other| other.name != old.name);
            }
            if object.kind == ObjectKind::Schema {
                if !wanted.contains_key(key) {
                    schemas.remove(&object.name.schema);
                }
                continue;
            }
            let Some(schema) = schemas.get_mut(&object.name.schema) else {
                continue;
            };
            match old {
                Entry::Relation(_) => {
                    schema.relations.retain(|other| other.name != *name);
                    // They can be in another schema for a moment.
                    for schema in schemas.values_mut() {
                        schema.sequences.retain(|other| {
                            let owner = other.owned_by.as_ref();
                            owner.is_none_or(|(table, _)| *table != object.name)
                        });
                    }
                }
                Entry::Routine(old) => schema.routines.retain(|other| {
                    let is_it = other.name == *name && Some(other.signature.as_str()) == detail;
                    !(is_it && other.kind == old.kind)
                }),
                Entry::Sequence(_) => schema.sequences.retain(|other| other.name != *name),
                Entry::Type(_) => schema.types.retain(|other| other.name != *name),
                Entry::Event(_) => schema.events.retain(|other| other.name != *name),
                Entry::Schema(_) | Entry::Extension(_) => {}
            }
        }
        // Schemas first, so that there is a place for the rest.
        for key in chosen {
            let Some((object, Entry::Schema(new))) = wanted.get(key) else {
                continue;
            };
            let old = schemas.remove(&object.name.schema).unwrap_or_default();
            let new = Schema {
                loaded: true,
                relations: old.relations,
                routines: old.routines,
                sequences: old.sequences,
                types: old.types,
                events: old.events,
                ..shell(new)
            };
            schemas.insert(new.name.clone(), new);
        }
        for key in chosen {
            let Some((object, new)) = wanted.get(key) else {
                continue;
            };
            if let Entry::Relation(_) = new {
                // Each goes to its own schema.
                for home in &self.wanted.schemas {
                    let Some(schema) = schemas.get_mut(&home.name) else {
                        continue;
                    };
                    let of_it = |s: &&Sequence| {
                        let owner = s.owned_by.as_ref();
                        owner.is_some_and(|(table, _)| *table == object.name)
                    };
                    for sequence in home.sequences.iter().filter(of_it) {
                        schema.sequences.retain(|other| other.name != sequence.name);
                        schema.sequences.push(sequence.clone());
                    }
                }
            }
            if let (Entry::Extension(new), Some(server)) = (new, &mut server) {
                server.extensions.push((*new).clone());
                server.extensions.sort_by(|a, b| a.name.cmp(&b.name));
            }
            let Some(schema) = schemas.get_mut(&object.name.schema) else {
                continue;
            };
            match *new {
                Entry::Relation(new) => schema.relations.push(new.clone()),
                Entry::Routine(new) => schema.routines.push(new.clone()),
                Entry::Sequence(new) => schema.sequences.push(new.clone()),
                Entry::Type(new) => schema.types.push(new.clone()),
                Entry::Event(new) => schema.events.push(new.clone()),
                Entry::Schema(_) | Entry::Extension(_) => {}
            }
        }
        sorted(Catalog {
            schemas: schemas.into_values().map(Arc::new).collect(),
            server: server.map(Arc::new),
        })
    }

    /// The script that makes these differences. `None` if none can be written
    /// for this database. Get `chosen` from [`choose`](Self::choose), or
    /// something may be missing.
    pub fn migrate(&self, chosen: &Chosen, options: &ChangeOptions) -> Option<Migration> {
        let ddl = self.writer().filter(|_| self.can_migrate())?;
        let keys: HashSet<Key> = chosen.objects.iter().map(key_of).collect();
        let renames = self.renames_of(&keys);
        let mixed = self.mixed(&keys, &renames);
        let options = ChangeOptions {
            include: Options {
                owners: self.include.owners || self.keeps_owners,
                ..self.include
            },
            ..options.clone()
        };
        let plan = ddl.alter(Change {
            from: &self.now,
            to: &mixed,
            renames: &renames,
            options: &options,
        })?;
        let back = ddl.alter(Change {
            from: &mixed,
            to: &self.now,
            renames: &reversed(&renames),
            options: &options,
        })?;
        let mut lost: Vec<String> = Vec::new();
        for step in &plan.steps {
            for warning in &step.warnings {
                if let Warning::LosesData(text) = warning {
                    let line = format!("{}: {text}", step.step.object.name);
                    if !lost.contains(&line) {
                        lost.push(line);
                    }
                }
            }
        }
        Some(Migration { plan, back, lost })
    }
}

/// The names of foreign keys and checks.
fn key_names<'a>(entry: Option<&Entry<'a>>) -> HashSet<&'a str> {
    let Some(Entry::Relation(table)) = entry else {
        return HashSet::new();
    };
    let checks = table.constraints.iter();
    let checks = checks.filter(|constraint| constraint.kind == ConstraintKind::Check);
    let checks = checks.map(|constraint| &*constraint.name);
    let keys = table.foreign_keys.iter().map(|key| &*key.name);
    checks.chain(keys).collect()
}

/// The same renames for the way back.
fn reversed(renames: &Renames) -> Renames {
    let new_name = |name: &ObjectName| {
        let mut objects = renames.objects.iter();
        let found = objects.find(|(old, _)| old.name == *name);
        found.map_or_else(|| name.clone(), |(_, new)| new.clone())
    };
    let turn = |parts: &[(ObjectName, String, String)]| {
        let parts = parts.iter();
        let parts = parts.map(|(name, old, new)| (new_name(name), new.clone(), old.clone()));
        parts.collect()
    };
    Renames {
        objects: renames
            .objects
            .iter()
            .map(|(old, new)| {
                let object = ObjectRef {
                    name: new.clone(),
                    ..old.clone()
                };
                (object, old.name.clone())
            })
            .collect(),
        columns: turn(&renames.columns),
        labels: turn(&renames.labels),
    }
}
