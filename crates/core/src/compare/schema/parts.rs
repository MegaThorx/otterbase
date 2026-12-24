//! What differs inside of one object.

use std::fmt::Debug;

use super::{Entry, State};
use crate::{
    catalog::*,
    ddl::{DdlWriter, Features, Options},
};

/// A part of an object, or one of its settings, that isn't the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartDiff {
    /// `None` for a setting of the object itself.
    pub kind: Option<ObjectKind>,
    /// The name of the part, or what the setting is about.
    pub name: String,
    /// What it is called now, if somebody said that it is the same.
    pub was: Option<String>,
    pub state: State,
    /// What it is, in a few words of SQL. Empty if it isn't there.
    pub now: String,
    pub wanted: String,
}

const ORDER: &str =
    "The columns stand in another order. That can't be changed, so it doesn't count.";

/// An object, and the sequences that belong to it.
type Side<'a> = (Entry<'a>, &'a [&'a Sequence]);

pub(super) fn compare(
    now: Side,
    wanted: Side,
    include: Options,
    ddl: Option<&dyn DdlWriter>,
) -> (Vec<PartDiff>, Vec<&'static str>) {
    let mut found = Found {
        parts: Vec::new(),
        include,
    };
    let mut notes = Vec::new();
    let features = ddl.map(DdlWriter::features).unwrap_or_default();
    match (now.0, wanted.0) {
        (Entry::Relation(old), Entry::Relation(new)) => {
            notes.extend(ddl.and_then(|ddl| ddl.unseen(old, new)));
            let is_same = ddl.and_then(|ddl| ddl.is_same(old, new));
            if is_same == Some(true) {
                return (Vec::new(), notes);
            }
            found.relation(&bare(old, include, features), &bare(new, include, features));
            let owned = |sequences: &[&Sequence]| -> Vec<Sequence> {
                let sequences = sequences.iter().map(|s| bare_sequence(s, include));
                sequences.collect()
            };
            found.sequences(&owned(now.1), &owned(wanted.1));
            if is_table(old) && is_table(new) && order_differs(old, new) {
                match features.column_order {
                    true => found.other("Order of the columns"),
                    false => notes.push(ORDER),
                }
            }
            if let (Some(false), Some(ddl)) = (is_same, ddl) {
                let mut parts = std::mem::take(&mut found.parts);
                parts.retain(|part| {
                    part.now.is_empty()
                        || part.now == part.wanted
                        || !ddl.is_same_text(&part.now, &part.wanted)
                });
                found.parts = parts;
                found.rest(&false, &true);
            }
        }
        (Entry::Routine(old), Entry::Routine(new)) => found.routine(old, new),
        (Entry::Sequence(old), Entry::Sequence(new)) => {
            let (old, new) = (bare_sequence(old, include), bare_sequence(new, include));
            found.common(
                (&old.owner, &new.owner),
                (&old.privileges, &new.privileges),
                (&old.comment, &new.comment),
            );
            found.setting("Numbers", &sequence_text(&old), &sequence_text(&new));
            found.rest(&old, &new);
        }
        (Entry::Type(old), Entry::Type(new)) => found.data_type(old, new),
        (Entry::Event(old), Entry::Event(new)) => {
            found.setting("Schedule", &old.schedule, &new.schedule);
            found.setting(
                "Enabled",
                &old.enabled.to_string(),
                &new.enabled.to_string(),
            );
            found.setting("Definition", &old.definition, &new.definition);
            if include.comments {
                found.setting("Comment", text(&old.comment), text(&new.comment));
            }
            let plain = |event: &Event| Event {
                owner: String::new(),
                comment: None,
                ..event.clone()
            };
            found.rest(&plain(old), &plain(new));
        }
        (Entry::Schema(old), Entry::Schema(new)) => {
            found.common(
                (&old.owner, &new.owner),
                (&old.privileges, &new.privileges),
                (&old.comment, &new.comment),
            );
            found.setting("Collation", text(&old.collation), text(&new.collation));
            if include.privileges && old.default_privileges != new.default_privileges {
                found.other("Privileges of new objects");
            }
        }
        (Entry::Extension(old), Entry::Extension(new)) => {
            found.setting("Version", &old.version, &new.version);
            found.setting("Schema", &old.schema, &new.schema);
            if include.comments {
                found.setting("Comment", text(&old.comment), text(&new.comment));
            }
        }
        // A view where a table was, or something like it.
        _ => found.other("Kind"),
    }
    (found.parts, notes)
}

fn text(text: &Option<String>) -> &str {
    text.as_deref().unwrap_or_default()
}

fn is_table(relation: &Relation) -> bool {
    !matches!(
        relation.kind,
        RelationKind::View | RelationKind::MaterializedView
    )
}

/// Whether the columns that both have come in another order.
fn order_differs(old: &Relation, new: &Relation) -> bool {
    let common = |of: &Relation, other: &Relation| -> Vec<String> {
        let columns = of
            .columns
            .iter()
            .filter(|c| other.column(&c.name).is_some());
        columns.map(|column| column.name.clone()).collect()
    };
    common(old, new) != common(new, old)
}

fn bare_sequence(sequence: &Sequence, include: Options) -> Sequence {
    let mut sequence = Sequence {
        id: 0,
        ..sequence.clone()
    };
    if !include.owners {
        sequence.owner.clear();
    }
    if !include.privileges {
        sequence.privileges = Privileges::default();
    }
    if !include.comments {
        sequence.comment = None;
    }
    sequence
}

/// Without what no script could change, or nobody asked about.
fn bare(relation: &Relation, include: Options, features: Features) -> Relation {
    let mut bare = relation.clone();
    bare.id = 0;
    bare.estimated_rows = None;
    // The definitions tell the same.
    bare.depends_on.clear();
    if is_table(relation) {
        bare.columns.sort_by(|a, b| a.name.cmp(&b.name));
    }
    if relation.kind == RelationKind::View && !features.view_columns {
        // The rest is a matter of the tables.
        bare.columns.iter_mut().for_each(|column| {
            *column = Column {
                name: std::mem::take(&mut column.name),
                ..Column::default()
            };
        });
    }
    for column in &mut bare.columns {
        (column.number, column.type_id) = (0, 0);
        if !include.privileges {
            column.privileges = Privileges::default();
        }
    }
    for index in &mut bare.indexes {
        index.id = 0;
    }
    if !include.owners {
        bare.owner.clear();
    }
    if !include.privileges {
        bare.privileges = Privileges::default();
    }
    if !include.comments {
        bare.comment = None;
        bare.columns.iter_mut().for_each(|c| c.comment = None);
        bare.constraints.iter_mut().for_each(|c| c.comment = None);
        bare.foreign_keys.iter_mut().for_each(|c| c.comment = None);
        bare.indexes.iter_mut().for_each(|c| c.comment = None);
        bare.triggers.iter_mut().for_each(|c| c.comment = None);
        bare.policies.iter_mut().for_each(|c| c.comment = None);
        bare.rules.iter_mut().for_each(|c| c.comment = None);
        bare.statistics.iter_mut().for_each(|c| c.comment = None);
    }
    bare
}

fn column_text(column: &Column) -> String {
    let mut text = column.type_name.clone();
    if let Some(collation) = &column.collation {
        text += &format!(" COLLATE {collation}");
    }
    if !column.nullable {
        text += " NOT NULL";
    }
    if let Some(default) = &column.default {
        text += &format!(" DEFAULT {default}");
    }
    match &column.generated {
        Generated::No => {}
        Generated::IdentityAlways => text += " GENERATED ALWAYS AS IDENTITY",
        Generated::IdentityByDefault => text += " GENERATED BY DEFAULT AS IDENTITY",
        Generated::Stored(sql) => text += &format!(" GENERATED ALWAYS AS ({sql}) STORED"),
        Generated::Virtual(sql) => text += &format!(" GENERATED ALWAYS AS ({sql}) VIRTUAL"),
    }
    if let Some(comment) = &column.comment {
        text += &format!(" COMMENT “{comment}”");
    }
    text
}

fn sequence_text(sequence: &Sequence) -> String {
    format!(
        "{} START {} INCREMENT {} MIN {} MAX {} CACHE {}{}",
        sequence.type_name,
        sequence.start,
        sequence.increment,
        sequence.min,
        sequence.max,
        sequence.cache,
        if sequence.cycles { " CYCLE" } else { "" }
    )
}

struct Found {
    parts: Vec<PartDiff>,
    include: Options,
}

impl Found {
    fn setting(&mut self, name: &str, now: &str, wanted: &str) {
        if now != wanted {
            self.parts.push(PartDiff {
                kind: None,
                name: name.to_owned(),
                was: None,
                state: State::Different,
                now: now.to_owned(),
                wanted: wanted.to_owned(),
            });
        }
    }

    /// Something that has no short text.
    fn other(&mut self, name: &str) {
        self.parts.push(PartDiff {
            kind: None,
            name: name.to_owned(),
            was: None,
            state: State::Different,
            now: String::new(),
            wanted: String::new(),
        });
    }

    /// Whatever nothing else has spoken of.
    fn rest<T: PartialEq>(&mut self, now: &T, wanted: &T) {
        if self.parts.is_empty() && now != wanted {
            self.other("Other settings");
        }
    }

    fn common(
        &mut self,
        owner: (&str, &str),
        privileges: (&Privileges, &Privileges),
        comment: (&Option<String>, &Option<String>),
    ) {
        if self.include.owners {
            self.setting("Owner", owner.0, owner.1);
        }
        if self.include.privileges && privileges.0 != privileges.1 {
            self.other("Privileges");
        }
        if self.include.comments {
            self.setting("Comment", text(comment.0), text(comment.1));
        }
    }

    fn list<T: PartialEq + Debug>(
        &mut self,
        kind: ObjectKind,
        now: &[T],
        wanted: &[T],
        name: impl Fn(&T) -> String,
        text: impl Fn(&T) -> String,
    ) {
        let mut push = |name: String, state, now: Option<&T>, wanted: Option<&T>| {
            let text = |side: Option<&T>| side.map(&text).unwrap_or_default();
            self.parts.push(PartDiff {
                kind: Some(kind),
                name,
                was: None,
                state,
                now: text(now),
                wanted: text(wanted),
            });
        };
        for new in wanted {
            let old = now.iter().find(|old| name(old) == name(new));
            match old {
                None => push(name(new), State::Missing, None, Some(new)),
                Some(old) if old != new => {
                    push(name(new), State::Different, Some(old), Some(new));
                }
                Some(_) => {}
            }
        }
        for old in now {
            if !wanted.iter().any(|new| name(new) == name(old)) {
                push(name(old), State::Extra, Some(old), None);
            }
        }
    }

    /// They go by their columns, as nobody cares what they are called.
    fn sequences(&mut self, now: &[Sequence], wanted: &[Sequence]) {
        let column = |sequence: &Sequence| {
            let owner = sequence.owned_by.as_ref();
            let column = owner.map_or("", |(_, column)| column);
            (column.to_owned(), sequence.identity)
        };
        let is_plain = |sequences: &[Sequence]| {
            let columns: std::collections::HashSet<_> = sequences.iter().map(column).collect();
            columns.len() == sequences.len()
        };
        let by_column = is_plain(now) && is_plain(wanted);
        let name = |sequence: &Sequence| match by_column {
            true => column(sequence).0,
            false => sequence.name.clone(),
        };
        let text = |s: &Sequence| format!("{} {}", s.name, sequence_text(s));
        self.list(ObjectKind::Sequence, now, wanted, name, text);
    }

    fn relation(&mut self, now: &Relation, wanted: &Relation) {
        if now.kind != wanted.kind {
            let kind = |relation: &Relation| ObjectKind::Relation(relation.kind).label();
            self.setting("Kind", kind(now), kind(wanted));
        }
        self.setting("Query", text(&now.definition), text(&wanted.definition));
        self.list(
            ObjectKind::Column,
            &now.columns,
            &wanted.columns,
            |c| c.name.clone(),
            column_text,
        );
        self.list(
            ObjectKind::Constraint,
            &now.constraints,
            &wanted.constraints,
            |c| c.name.clone(),
            |c| c.definition.clone(),
        );
        self.list(
            ObjectKind::ForeignKey,
            &now.foreign_keys,
            &wanted.foreign_keys,
            |c| c.name.clone(),
            |c| c.definition.clone(),
        );
        // Those of constraints were spoken of already.
        let own = |relation: &Relation| -> Vec<Index> {
            let own = relation.indexes.iter().filter(|index| !index.constraint);
            own.cloned().collect()
        };
        self.list(
            ObjectKind::Index,
            &own(now),
            &own(wanted),
            |c| c.name.clone(),
            |c| c.definition.clone(),
        );
        self.list(
            ObjectKind::Trigger,
            &now.triggers,
            &wanted.triggers,
            |c| c.name.clone(),
            |c| c.definition.clone(),
        );
        self.list(
            ObjectKind::Policy,
            &now.policies,
            &wanted.policies,
            |c| c.name.clone(),
            |c| format!("{} {}", c.command, text(&c.using)),
        );
        self.list(
            ObjectKind::Rule,
            &now.rules,
            &wanted.rules,
            |c| c.name.clone(),
            |c| c.definition.clone(),
        );
        self.common(
            (&now.owner, &wanted.owner),
            (&now.privileges, &wanted.privileges),
            (&now.comment, &wanted.comment),
        );
        let options = |relation: &Relation| relation.options.join(", ");
        self.setting("Options", &options(now), &options(wanted));
        let partitions = |relation: &Relation| {
            let key = relation.partition_key.clone();
            key.or(relation.partitions.clone()).unwrap_or_default()
        };
        self.setting("Partitions", &partitions(now), &partitions(wanted));
        let bound = |relation: &Relation| {
            let of = relation.partition_of.as_ref();
            of.map(|of| format!("{} {}", of.parent, of.bound))
                .unwrap_or_default()
        };
        self.setting("Partition of", &bound(now), &bound(wanted));
        self.rest(now, wanted);
    }

    fn routine(&mut self, now: &Routine, wanted: &Routine) {
        self.setting("Arguments", &now.arguments, &wanted.arguments);
        self.setting("Result", text(&now.returns), text(&wanted.returns));
        self.setting(
            "Definition",
            text(&now.definition),
            text(&wanted.definition),
        );
        self.common(
            (&now.owner, &wanted.owner),
            (&now.privileges, &wanted.privileges),
            (&now.comment, &wanted.comment),
        );
        let (old, new) = (now.settings.join(", "), wanted.settings.join(", "));
        self.setting("Settings", &old, &new);
    }

    fn data_type(&mut self, now: &DataType, wanted: &DataType) {
        if now.kind != wanted.kind {
            self.other("Kind");
        }
        self.setting("Labels", &now.labels.join(", "), &wanted.labels.join(", "));
        let fields = |of: &DataType| -> Vec<Field> {
            let mut fields = of.fields.clone();
            if !self.include.comments {
                fields.iter_mut().for_each(|field| field.comment = None);
            }
            fields
        };
        let (old, new) = (fields(now), fields(wanted));
        self.list(
            ObjectKind::Column,
            &old,
            &new,
            |field| field.name.clone(),
            |field| field.type_name.clone(),
        );
        let domain = |of: &DataType| {
            let Some(domain) = &of.domain else {
                return String::new();
            };
            let mut text = domain.base_type.clone();
            if !domain.nullable {
                text += " NOT NULL";
            }
            if let Some(default) = &domain.default {
                text += &format!(" DEFAULT {default}");
            }
            for (name, check) in &domain.checks {
                text += &format!(" CONSTRAINT {name} {check}");
            }
            text
        };
        self.setting("Domain", &domain(now), &domain(wanted));
        self.setting("Parts", &now.parts.join(", "), &wanted.parts.join(", "));
        self.common(
            (&now.owner, &wanted.owner),
            (&now.privileges, &wanted.privileges),
            (&now.comment, &wanted.comment),
        );
        self.rest(&(&now.domain, &old), &(&wanted.domain, &new));
    }
}
