//! Things that may only have another name.

use std::collections::HashSet;

use super::{Entry, SchemaDiff, State, entries, key_of};
use crate::{catalog::*, ddl::Renames};

/// An object or column that could be the same thing under another name. It is
/// a guess, so somebody has to agree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The object that has another name, or whose column has.
    pub object: ObjectRef,
    /// The new name of the object.
    pub to: ObjectName,
    /// The old and the new name of a column.
    pub column: Option<(String, String)>,
    /// How much they have in common, in percent.
    pub likeness: u8,
}

/// Less than this is no reason to ask.
const ENOUGH: f32 = 0.6;

/// How similar two names are, from 0 to 1, by the pairs of letters in them.
fn alike(a: &str, b: &str) -> f32 {
    let pairs = |name: &str| -> HashSet<(char, char)> {
        let chars: Vec<char> = name.to_lowercase().chars().collect();
        chars.windows(2).map(|pair| (pair[0], pair[1])).collect()
    };
    let (a, b) = (pairs(a), pairs(b));
    if a.is_empty() || b.is_empty() {
        return 0.;
    }
    2. * a.intersection(&b).count() as f32 / (a.len() + b.len()) as f32
}

fn share(common: f32, a: usize, b: usize) -> f32 {
    match a.max(b) {
        0 => 0.,
        most => common / most as f32,
    }
}

/// How much two objects of the same kind have in common, from 0 to 1.
fn likeness(a: &Entry, b: &Entry, names: f32) -> f32 {
    match (a, b) {
        (Entry::Relation(a), Entry::Relation(b)) if a.kind == b.kind => {
            if a.definition.is_some() && a.definition == b.definition {
                return 1.;
            }
            let same = a.columns.iter().map(|column| match b.column(&column.name) {
                Some(other) if other.type_name == column.type_name => 1.,
                // The type may have changed along with the name.
                Some(_) => 0.7,
                None => 0.,
            });
            let columns = share(same.sum(), a.columns.len(), b.columns.len());
            // Many small tables have nothing but an id and a name.
            match a.columns.len().max(b.columns.len()) {
                0..=3 => columns * (0.5 + names / 2.),
                _ => columns * (0.85 + names * 0.15),
            }
        }
        (Entry::Type(a), Entry::Type(b)) if a.kind == b.kind => {
            let same = match a.kind {
                DataTypeKind::Enum => a.labels == b.labels,
                DataTypeKind::Composite => a.fields == b.fields,
                _ => a.domain == b.domain && a.parts == b.parts,
            };
            if same { 0.7 + names * 0.3 } else { 0. }
        }
        (Entry::Sequence(a), Entry::Sequence(b)) => {
            let same = (a.start, a.increment, a.max) == (b.start, b.increment, b.max);
            if same { names } else { 0. }
        }
        (Entry::Routine(a), Entry::Routine(b)) if a.kind == b.kind => {
            // The name stands in the definition.
            let body = |of: &Routine| {
                let text = of.definition.clone().unwrap_or_default();
                text.replace(&of.name, "")
            };
            let same = a.signature == b.signature && body(a) == body(b);
            if same { 0.8 + names * 0.2 } else { 0. }
        }
        _ => 0.,
    }
}

impl SchemaDiff {
    /// What may have been renamed, the likeliest first. Nothing of this is
    /// taken for granted: see [`SchemaDiff::accept`].
    pub fn suggestions(&self) -> Vec<Suggestion> {
        if !self.can_migrate() {
            return Vec::new();
        }
        let (now, wanted) = (entries(&self.renamed), entries(&self.wanted));
        let of = |state: State| self.items.iter().filter(move |item| item.state == state);
        let mut found = Vec::new();
        let missing: Vec<_> = of(State::Missing).collect();
        for old in of(State::Extra) {
            let Some((_, a)) = now.get(&key_of(&old.object)) else {
                continue;
            };
            for new in &missing {
                if new.object.name.schema != old.object.name.schema {
                    continue;
                }
                let Some((_, b)) = wanted.get(&key_of(&new.object)) else {
                    continue;
                };
                let names = alike(&old.object.name.name, &new.object.name.name);
                let score = likeness(a, b, names);
                if score >= ENOUGH {
                    found.push(Suggestion {
                        object: old.object.clone(),
                        to: new.object.name.clone(),
                        column: None,
                        likeness: (score * 100.) as u8,
                    });
                }
            }
        }
        for item in of(State::Different) {
            let key = key_of(&item.object);
            if let (Some((_, Entry::Relation(a))), Some((_, Entry::Relation(b)))) =
                (now.get(&key), wanted.get(&key))
                && a.definition.is_none()
            {
                self.columns(&item.object, a, b, &mut found);
            }
        }
        found.sort_by_key(|pair| std::cmp::Reverse(pair.likeness));
        // Each thing is only one other.
        let mut taken = HashSet::new();
        found.retain(|suggestion| {
            let (old, new) = suggestion.column.clone().unwrap_or_default();
            let object = key_of(&suggestion.object);
            let from = (0, object.clone(), old);
            let to = match &suggestion.column {
                Some(_) => (1, object, new),
                None => (1, (object.0, suggestion.to.clone(), object.2), new),
            };
            let is_free = !taken.contains(&from) && !taken.contains(&to);
            if is_free {
                taken.insert(from);
                taken.insert(to);
            }
            is_free
        });
        found
    }

    fn columns(&self, object: &ObjectRef, a: &Relation, b: &Relation, found: &mut Vec<Suggestion>) {
        for (place, old) in a.columns.iter().enumerate() {
            if b.column(&old.name).is_some() || old.inherited {
                continue;
            }
            for (new_place, new) in b.columns.iter().enumerate() {
                let fits = a.column(&new.name).is_none()
                    && old.type_name == new.type_name
                    && old.generated == new.generated;
                if !fits {
                    continue;
                }
                let mut score = 0.45 + alike(&old.name, &new.name) * 0.35;
                if place == new_place {
                    score += 0.1;
                }
                if (&old.default, old.nullable) == (&new.default, new.nullable) {
                    score += 0.1;
                }
                if score >= ENOUGH {
                    found.push(Suggestion {
                        object: object.clone(),
                        to: object.name.clone(),
                        column: Some((old.name.clone(), new.name.clone())),
                        likeness: (score * 100.) as u8,
                    });
                }
            }
        }
    }

    /// Takes a suggestion for true and compares again.
    pub fn accept(&mut self, suggestion: &Suggestion) {
        let mut renames: Renames = self.renames().clone();
        // Renames go by the names from before all of them.
        let old_name = |name: &ObjectName| {
            let mut objects = renames.objects.iter();
            let found = objects.find(|(_, new)| new == name);
            found.map_or_else(|| name.clone(), |(old, _)| old.name.clone())
        };
        match &suggestion.column {
            Some((old, new)) => {
                let table = old_name(&suggestion.object.name);
                renames.columns.push((table, old.clone(), new.clone()));
            }
            None => renames
                .objects
                .push((suggestion.object.clone(), suggestion.to.clone())),
        }
        self.set_renames(renames);
    }

    /// Takes back that an object, or a column of it, has only another name.
    pub fn reject(&mut self, object: &ObjectRef, column: Option<&str>) {
        let mut renames: Renames = self.renames().clone();
        let mut objects = renames.objects.iter();
        let old = objects.find(|(old, new)| *new == object.name && old.kind == object.kind);
        let old = old.map_or_else(|| object.name.clone(), |(old, _)| old.name.clone());
        match column {
            Some(column) => renames
                .columns
                .retain(|(table, _, new)| !(*table == old && new == column)),
            None => {
                renames.objects.retain(|(other, _)| other.name != old);
                renames.columns.retain(|(table, _, _)| *table != old);
            }
        }
        self.set_renames(renames);
    }
}
