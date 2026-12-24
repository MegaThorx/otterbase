//! Small changes of one object, as two states to compare.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::{
    Change, ChangeOptions, DdlWriter, Plan, Renames,
    design::{TableDesign, put, schema_or_new},
};
use crate::catalog::*;

/// What to compare: the old state, the new one, and what was renamed.
#[derive(Debug, Clone, Default)]
pub struct Changed {
    pub from: Catalog,
    pub to: Catalog,
    pub renames: Renames,
}

impl Changed {
    pub fn plan(&self, ddl: &dyn DdlWriter, options: &ChangeOptions) -> Option<Plan> {
        ddl.alter(self.change(options))
    }

    pub fn change<'a>(&'a self, options: &'a ChangeOptions) -> Change<'a> {
        Change {
            from: &self.from,
            to: &self.to,
            renames: &self.renames,
            options,
        }
    }

    /// Gives an object another name or schema. A part of a table takes only
    /// the name. `None` if the catalog doesn't have it.
    pub fn rename(
        ddl: &dyn DdlWriter,
        from: &Catalog,
        object: &ObjectRef,
        name: &ObjectName,
    ) -> Option<Self> {
        let mut renames = Renames::default();
        let part = object.detail.clone().unwrap_or_default();
        let to = match object.kind {
            ObjectKind::Column => {
                let table = object.name.clone();
                renames.columns.push((table, part, name.name.clone()));
                ddl.rename(from, &renames)
            }
            kind if kind.is_part() => {
                let mut to = from.clone();
                let new = name.name.clone();
                edit_table(&mut to, &object.name, |table| match kind {
                    ObjectKind::Constraint => {
                        // Its index has the same name.
                        for index in &mut table.indexes {
                            if index.name == part {
                                index.name.clone_from(&new);
                            }
                        }
                        let mut all = table.constraints.iter_mut();
                        all.find(|c| c.name == part)
                            .map(|c| (c.name, c.unnamed) = (new, false))
                    }
                    ObjectKind::ForeignKey => {
                        let mut all = table.foreign_keys.iter_mut();
                        all.find(|k| k.name == part)
                            .map(|k| (k.name, k.unnamed) = (new, false))
                    }
                    ObjectKind::Index => {
                        let mut all = table.indexes.iter_mut();
                        all.find(|i| i.name == part).map(|i| i.name = new)
                    }
                    ObjectKind::Trigger => {
                        let mut all = table.triggers.iter_mut();
                        all.find(|t| t.name == part).map(|t| t.name = new)
                    }
                    ObjectKind::Policy => {
                        let mut all = table.policies.iter_mut();
                        all.find(|p| p.name == part).map(|p| p.name = new)
                    }
                    ObjectKind::Rule => {
                        let mut all = table.rules.iter_mut();
                        all.find(|r| r.name == part).map(|r| r.name = new)
                    }
                    _ => None,
                })??;
                to
            }
            _ => {
                let object = ObjectRef {
                    detail: object.detail.clone(),
                    ..object.clone()
                };
                renames.objects.push((object, name.clone()));
                ddl.rename(from, &renames)
            }
        };
        Some(Self {
            from: from.clone(),
            to,
            renames,
        })
    }

    /// Takes a column, constraint, or foreign key out of its table. What only
    /// concerns that column goes with it. `Err` says why it can't go, and
    /// `None` that it isn't there.
    pub fn without(
        ddl: &dyn DdlWriter,
        from: &Catalog,
        object: &ObjectRef,
    ) -> Option<Result<Self, String>> {
        let part = object.detail.as_deref()?;
        let mut design = TableDesign::open(from.clone().into(), &object.name)?;
        let table = &mut design.table;
        match object.kind {
            ObjectKind::Column => {
                let ix = table.columns.iter().position(|c| c.name == part)?;
                design.remove_column(ix);
            }
            ObjectKind::Constraint => {
                let ix = table.constraints.iter().position(|c| c.name == part)?;
                table.constraints.remove(ix);
            }
            ObjectKind::ForeignKey => {
                let ix = table.foreign_keys.iter().position(|k| k.name == part)?;
                table.foreign_keys.remove(ix);
            }
            _ => return None,
        }
        let problems = design.problems(ddl);
        if !problems.is_empty() {
            let lines: Vec<_> = problems.iter().map(ToString::to_string).collect();
            return Some(Err(lines.join("\n")));
        }
        Some(Ok(design.changed(ddl)))
    }

    /// Whether something else has the name that an object is to get, as far as
    /// the catalog knows. It would have to go otherwise. `exact_tables` says
    /// whether the server tells tables apart by upper and lower case.
    pub fn is_taken(
        ddl: &dyn DdlWriter,
        from: &Catalog,
        object: &ObjectRef,
        name: &ObjectName,
        exact_tables: bool,
    ) -> bool {
        let own = match object.kind.is_part() {
            true => object.detail.as_deref().unwrap_or_default(),
            false => &object.name.name,
        };
        let new = name.name.as_str();
        let exact = match object.kind {
            ObjectKind::Relation(_) | ObjectKind::Sequence => exact_tables,
            _ => ddl.features().exact_names,
        };
        let same = |a: &str, b: &str| a == b || (!exact && a.to_lowercase() == b.to_lowercase());
        // The object itself is no obstacle to another case of its name.
        let clashes = |other: &str| other != own && same(other, new);
        let schema_of_it = match object.kind.is_part() {
            true => &object.name.schema,
            false => &name.schema,
        };
        let Some(schema) = from.schema(schema_of_it) else {
            return false;
        };
        let moves = !object.kind.is_part() && object.name.schema != name.schema;
        let clashes = |other: &str| clashes(other) || (moves && same(other, new));
        let relations = || {
            let relations = schema.relations.iter().map(|other| &other.name);
            relations.chain(schema.sequences.iter().map(|other| &other.name))
        };
        let table = || schema.relation(&object.name.name);
        match object.kind {
            ObjectKind::Relation(_) | ObjectKind::Sequence => {
                relations().any(|other| clashes(other))
            }
            ObjectKind::Routine(kind) => schema.routines.iter().any(|other| {
                let signature = object.detail.as_deref().unwrap_or_default();
                other.kind == kind
                    && clashes(&other.name)
                    && (!exact || other.signature == signature)
            }),
            ObjectKind::Event => schema.events.iter().any(|other| clashes(&other.name)),
            ObjectKind::Column => {
                table().is_some_and(|table| table.columns.iter().any(|c| clashes(&c.name)))
            }
            ObjectKind::Index => {
                table().is_some_and(|table| table.indexes.iter().any(|i| clashes(&i.name)))
            }
            ObjectKind::Constraint => {
                table().is_some_and(|table| table.constraints.iter().any(|c| clashes(&c.name)))
            }
            ObjectKind::ForeignKey => {
                table().is_some_and(|table| table.foreign_keys.iter().any(|k| clashes(&k.name)))
            }
            ObjectKind::Trigger => {
                table().is_some_and(|table| table.triggers.iter().any(|t| clashes(&t.name)))
            }
            _ => false,
        }
    }

    /// Changes the owner, the comment, or both. `None` stands for what stays.
    pub fn describe(
        from: &Catalog,
        object: &ObjectRef,
        owner: Option<&str>,
        comment: Option<Option<String>>,
    ) -> Option<Self> {
        let mut to = from.clone();
        let set = |old_owner: Option<&mut String>, old_comment: &mut Option<String>| {
            if let (Some(old), Some(owner)) = (old_owner, owner) {
                *old = owner.to_owned();
            }
            if let Some(comment) = &comment {
                old_comment.clone_from(comment);
            }
        };
        if object.kind.is_part() {
            let part = object.detail.as_deref()?;
            edit_table(&mut to, &object.name, |table| {
                let comment = match object.kind {
                    ObjectKind::Column => {
                        let mut all = table.columns.iter_mut();
                        &mut all.find(|c| c.name == part)?.comment
                    }
                    ObjectKind::Constraint => {
                        let mut all = table.constraints.iter_mut();
                        &mut all.find(|c| c.name == part)?.comment
                    }
                    ObjectKind::ForeignKey => {
                        let mut all = table.foreign_keys.iter_mut();
                        &mut all.find(|c| c.name == part)?.comment
                    }
                    ObjectKind::Index => {
                        let mut all = table.indexes.iter_mut();
                        &mut all.find(|c| c.name == part)?.comment
                    }
                    ObjectKind::Trigger => {
                        let mut all = table.triggers.iter_mut();
                        &mut all.find(|c| c.name == part)?.comment
                    }
                    ObjectKind::Policy => {
                        let mut all = table.policies.iter_mut();
                        &mut all.find(|c| c.name == part)?.comment
                    }
                    ObjectKind::Rule => {
                        let mut all = table.rules.iter_mut();
                        &mut all.find(|c| c.name == part)?.comment
                    }
                    _ => return None,
                };
                set(None, comment);
                Some(())
            })??;
        } else {
            let mut schema = (**to.schema(&object.name.schema)?).clone();
            let name = &object.name.name;
            match object.kind {
                ObjectKind::Schema => set(Some(&mut schema.owner), &mut schema.comment),
                ObjectKind::Relation(_) => {
                    let mut all = schema.relations.iter_mut();
                    let found = all.find(|other| other.name == *name)?;
                    set(Some(&mut found.owner), &mut found.comment);
                }
                ObjectKind::Routine(_) => {
                    let signature = object.detail.as_deref().unwrap_or_default();
                    let mut all = schema.routines.iter_mut();
                    let found =
                        all.find(|other| other.name == *name && other.signature == signature)?;
                    set(Some(&mut found.owner), &mut found.comment);
                }
                ObjectKind::Sequence => {
                    let mut all = schema.sequences.iter_mut();
                    let found = all.find(|other| other.name == *name)?;
                    set(Some(&mut found.owner), &mut found.comment);
                }
                ObjectKind::Type(_) => {
                    let mut all = schema.types.iter_mut();
                    let found = all.find(|other| other.name == *name)?;
                    set(Some(&mut found.owner), &mut found.comment);
                }
                ObjectKind::Event => {
                    let mut all = schema.events.iter_mut();
                    let found = all.find(|other| other.name == *name)?;
                    set(None, &mut found.comment);
                }
                _ => return None,
            }
            put(&mut to, schema);
        }
        Some(Self {
            from: from.clone(),
            to,
            renames: Renames::default(),
        })
    }

    /// Puts a sequence in place of the one of this name, or a new one. The
    /// name inside of `sequence` is the new one.
    pub fn sequence(
        ddl: &dyn DdlWriter,
        from: &Catalog,
        old: Option<&ObjectName>,
        schema: &str,
        sequence: Sequence,
    ) -> Self {
        let new = ObjectName::new(schema, sequence.name.clone());
        let at = old.unwrap_or(&new);
        let (mut from, mut to) = (from.clone(), from.clone());
        let mut place = schema_or_new(&mut from, &mut to, &at.schema);
        place.sequences.retain(|other| other.name != at.name);
        place.sequences.push(Sequence {
            name: at.name.clone(),
            ..sequence
        });
        place.sequences.sort_by(|a, b| a.name.cmp(&b.name));
        put(&mut to, place);
        let object = ObjectRef::new(ObjectKind::Sequence, at.clone());
        finish(ddl, from, to, object, &new, Renames::default())
    }

    /// The same for a type.
    pub fn data_type(
        ddl: &dyn DdlWriter,
        from: &Catalog,
        old: Option<&ObjectName>,
        schema: &str,
        design: &TypeDesign,
    ) -> Self {
        let new = ObjectName::new(schema, design.data_type.name.clone());
        let at = old.unwrap_or(&new);
        let (mut from, mut to) = (from.clone(), from.clone());
        let mut place = schema_or_new(&mut from, &mut to, &at.schema);
        let mut data_type = design.data_type.clone();
        data_type.name.clone_from(&at.name);
        let mut renames = Renames::default();
        // Under names that nothing else has, until all are exchanged at once.
        let keys = design.parts.iter().enumerate();
        let keys = keys.map(|(ix, part)| part.old.clone().unwrap_or(format!("new part {ix}")));
        let keys: Vec<String> = keys.collect();
        let mut all = Renames::default();
        for (key, part) in keys.iter().zip(&design.parts) {
            if *key == part.name {
                continue;
            }
            let rename = (at.clone(), key.clone(), part.name.clone());
            let (list, every) = match data_type.kind {
                DataTypeKind::Enum => (&mut renames.labels, &mut all.labels),
                _ => (&mut renames.columns, &mut all.columns),
            };
            if part.old.is_some() {
                list.push(rename.clone());
            }
            every.push(rename);
        }
        match data_type.kind {
            DataTypeKind::Enum => data_type.labels = keys,
            DataTypeKind::Composite => {
                data_type.fields = keys
                    .into_iter()
                    .zip(&design.parts)
                    .map(|(name, part)| Field {
                        name,
                        ..part.field.clone()
                    })
                    .collect();
            }
            _ => {}
        }
        let kind = ObjectKind::Type(data_type.kind);
        place.types.retain(|other| other.name != at.name);
        place.types.push(data_type);
        place.types.sort_by(|a, b| a.name.cmp(&b.name));
        put(&mut to, place);
        let to = ddl.rename(&to, &all);
        let object = ObjectRef::new(kind, at.clone());
        finish(ddl, from, to, object, &new, renames)
    }
}

fn finish(
    ddl: &dyn DdlWriter,
    from: Catalog,
    to: Catalog,
    object: ObjectRef,
    new: &ObjectName,
    mut renames: Renames,
) -> Changed {
    let mut to = to;
    if object.name != *new {
        let rename = Renames {
            objects: vec![(object, new.clone())],
            ..Renames::default()
        };
        to = ddl.rename(&to, &rename);
        renames.objects = rename.objects;
    }
    Changed { from, to, renames }
}

/// A type while somebody works on it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeDesign {
    /// Its labels and fields are in `parts`.
    pub data_type: DataType,
    pub parts: Vec<TypePart>,
}

/// A label of an enum, or a field of a composite type.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypePart {
    /// What the server calls it, if it is there already.
    pub old: Option<String>,
    pub name: String,
    /// Without its name. Only for a field.
    pub field: Field,
}

impl TypeDesign {
    pub fn new(data_type: DataType) -> Self {
        let labels = data_type.labels.iter().map(|label| TypePart {
            old: Some(label.clone()),
            name: label.clone(),
            field: Field::default(),
        });
        let fields = data_type.fields.iter().map(|field| TypePart {
            old: Some(field.name.clone()),
            name: field.name.clone(),
            field: field.clone(),
        });
        Self {
            parts: labels.chain(fields).collect(),
            data_type,
        }
    }

    /// Why there can't be a script yet.
    pub fn problem(&self) -> Option<String> {
        if self.data_type.name.trim().is_empty() {
            return Some("The type needs a name.".into());
        }
        let what = match self.data_type.kind {
            DataTypeKind::Enum => "value",
            _ => "field",
        };
        let mut seen = HashSet::new();
        for part in &self.parts {
            if part.name.is_empty() {
                return Some(format!("Each {what} needs a name."));
            }
            if !seen.insert(&part.name) {
                return Some(format!("There are two {what}s called {}.", part.name));
            }
            if self.data_type.kind == DataTypeKind::Composite
                && part.field.type_name.trim().is_empty()
            {
                return Some(format!("The field {} needs a type.", part.name));
            }
        }
        let domain = self.data_type.domain.as_ref();
        if domain.is_some_and(|domain| domain.base_type.trim().is_empty()) {
            return Some("The domain needs a type that it is based on.".into());
        }
        None
    }
}

pub(super) fn edit_table<T>(
    catalog: &mut Catalog,
    name: &ObjectName,
    act: impl FnOnce(&mut Relation) -> T,
) -> Option<T> {
    let mut schema = (**catalog.schema(&name.schema)?).clone();
    let mut relations = schema.relations.iter_mut();
    let table = relations.find(|relation| relation.name == name.name)?;
    let result = act(table);
    put(catalog, schema);
    Some(result)
}
