//! Turns one state of the databases into another.
//!
//! Neither server can take back a change of a definition, so every statement
//! is final once it has run. That is why changes of a table are joined into
//! one statement as far as possible, and why nothing is dropped that isn't in
//! the way before all that is new is there.

use std::collections::{HashMap, HashSet};

use super::{
    Settings, Stage as Written, Writer, definer_in, literal,
    objects::{self, Replace},
    project::{Names, Reach, renamed},
    qualified, quoted,
    table::{Changes, Clause, Pair, Touched, settled},
    with_settings, without_definer,
};
use crate::{
    catalog::*,
    ddl::{Change, Plan, PlanStep, Renames, Warning, order},
};

/// What isn't looked after when a table or view is renamed.
pub const RENAMED: &str = "Routines and events that name it keep the old name.";

/// When a step runs. Within a stage, steps stay in the order in which they
/// were made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Schemas,
    /// Whether the server takes new definitions, before anything is different.
    Trials,
    /// Triggers that go, before the columns they name.
    Triggers,
    Keys,
    /// What has a name that something else gets.
    InTheWay,
    Renames,
    Sequences,
    /// Before anything else about these tables.
    Columns,
    Alter,
    /// After the tables that these refer to.
    Create,
    ForeignKeys,
    Routines,
    Views,
    Reactions,
    Privileges,
    Drops,
    DropSchemas,
}

struct Alter<'a> {
    change: Change<'a>,
    is_maria: bool,
    names: Names,
    /// The old state as the server has it after the renames.
    old: Catalog,
    to: Catalog,
    steps: Vec<(Stage, PlanStep, Settings)>,
}

pub fn alter(change: Change<'_>, is_maria: bool) -> Plan {
    let settle = |catalog: &Catalog| Catalog {
        schemas: catalog
            .schemas
            .iter()
            .filter(|schema| !schema.system)
            .map(|schema| {
                let mut schema = (**schema).clone();
                schema.relations = schema.relations.iter().map(settled).collect();
                schema.into()
            })
            .collect(),
        server: None,
    };
    let mut from = settle(change.from);
    let names = Names::new(&with_columns_aside(&from, change), is_maria);
    let displaced = make_room(&mut from, change.renames);
    let old = names.project(&from, Reach::Server);
    let mut alter = Alter {
        change,
        is_maria,
        names,
        old,
        to: settle(change.to),
        steps: Vec::new(),
    };
    for (object, warning) in displaced {
        let step = alter.drop(Stage::InTheWay, object);
        step.warnings.extend(warning);
    }
    alter.schemas(&from);
    alter.relations(&from);
    alter.sequences(&from);
    alter.routines(&from);
    alter.events(&from);
    alter.try_definers(&from);
    let mut steps = alter.steps;
    steps.sort_by_key(|(stage, ..)| *stage);
    let steps = steps
        .into_iter()
        .map(|(_, step, settings)| (step, settings));
    finish(steps.collect())
}

/// The renames, and another name for each column that goes while a different one
/// gets its name. Otherwise there would be two of that name, and the wrong one
/// could stay.
fn with_columns_aside(from: &Catalog, change: Change<'_>) -> Renames {
    let mut renames = change.renames.clone();
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    for schema in &from.schemas {
        for table in &schema.relations {
            let name = named(&schema.name, &table.name);
            let own = change.renames.columns.iter();
            let own: Vec<_> = own.filter(|(table, ..)| *table == name).collect();
            for column in &table.columns {
                let is_renamed = own.iter().any(|(_, old, _)| same(old, &column.name));
                let is_wanted = own.iter().any(|(_, _, new)| same(new, &column.name));
                if is_renamed || !is_wanted {
                    continue;
                }
                let near = named(&schema.name, &column.name);
                let aside = objects::free_name(&near, |name| {
                    let known = table.columns.iter().any(|c| same(&c.name, &name.name));
                    known || own.iter().any(|(_, _, new)| same(new, &name.name))
                });
                renames
                    .columns
                    .push((name.clone(), column.name.clone(), aside.name));
            }
        }
    }
    renames
}

/// Takes out what has a name that something else gets by a rename, and isn't
/// renamed itself. Otherwise there would be two of that name.
fn make_room(from: &mut Catalog, renames: &Renames) -> Vec<(ObjectRef, Option<Warning>)> {
    let family = |kind: ObjectKind| match kind {
        ObjectKind::Relation(_) | ObjectKind::Sequence => Some(None),
        ObjectKind::Routine(kind) => Some(Some(kind)),
        _ => None,
    };
    let mut gone = Vec::new();
    for schema in &mut from.schemas {
        let mut goes = |object: ObjectRef| {
            let own = family(object.kind);
            let mut all = renames
                .objects
                .iter()
                .filter(|(old, _)| family(old.kind) == own);
            let stays = all.clone().any(|(old, _)| old.name == object.name)
                || !all.any(|(_, new)| *new == object.name);
            if !stays {
                gone.push(object);
            }
            stays
        };
        let place = schema.name.clone();
        let mut own = (**schema).clone();
        own.relations
            .retain(|r| goes(relation_ref(r, &named(&place, &r.name))));
        own.sequences
            .retain(|s| goes(ObjectRef::new(ObjectKind::Sequence, named(&place, &s.name))));
        own.routines.retain(|r| {
            let kind = ObjectKind::Routine(r.kind);
            goes(ObjectRef::new(kind, named(&place, &r.name)).with_detail(&r.signature))
        });
        *schema = own.into();
    }
    let with_warning = |object: ObjectRef| {
        let holds_rows = matches!(object.kind,
            ObjectKind::Relation(kind) if kind != RelationKind::View);
        let text = format!("All rows of {} are lost.", object.name);
        (object, holds_rows.then_some(Warning::LosesData(text)))
    };
    gone.into_iter().map(with_warning).collect()
}

/// Puts what the session has to be set to between the steps.
pub fn finish(steps: Vec<(PlanStep, Settings)>) -> Plan {
    let steps = with_settings(
        steps,
        |step| &step.step.object,
        |step| &step.step.sql,
        |object, sql| PlanStep::new(object, sql).session(),
    );
    let mut plan = Plan {
        delimiter: super::free_delimiter(steps.iter().map(|step| step.step.sql.as_str())),
        steps,
    };
    plan.steps.iter_mut().for_each(|step| step.alone = true);
    plan
}

fn named(schema: &str, name: &str) -> ObjectName {
    ObjectName::new(schema, name)
}

fn relation_ref(relation: &Relation, name: &ObjectName) -> ObjectRef {
    ObjectRef::new(ObjectKind::Relation(relation.kind), name.clone())
}

fn is_view(relation: &Relation) -> bool {
    relation.kind == RelationKind::View
}

/// All tables and views by name, of the schemas that both states know.
fn all<'c>(catalog: &'c Catalog, other: &Catalog) -> Vec<(ObjectName, &'c Relation)> {
    let known = |schema: &&std::sync::Arc<Schema>| {
        schema.loaded && other.schema(&schema.name).is_none_or(|other| other.loaded)
    };
    let schemas = catalog.schemas.iter().filter(known);
    schemas
        .flat_map(|schema| {
            let relations = schema.relations.iter();
            relations.map(|relation| (named(&schema.name, &relation.name), relation))
        })
        .collect()
}

impl Alter<'_> {
    fn push(&mut self, stage: Stage, object: ObjectRef, sql: String) -> &mut PlanStep {
        self.steps
            .push((stage, PlanStep::new(object, sql), Settings::new()));
        let (_, step, _) = self.steps.last_mut().expect("it was just added");
        step
    }

    /// Runs the writer that also creates everything from nothing.
    fn write(&mut self, stage: Stage, write: impl FnOnce(&mut Writer)) {
        let mut writer = Writer::new(self.change.options.include);
        write(&mut writer);
        for (written, step, settings) in writer.steps {
            let stage = match written {
                Written::Privileges => Stage::Privileges,
                _ => stage,
            };
            let step = PlanStep {
                step,
                ..PlanStep::new(ObjectRef::schema(""), "")
            };
            self.steps.push((stage, step, settings));
        }
    }

    fn drop(&mut self, stage: Stage, object: ObjectRef) -> &mut PlanStep {
        let sql = super::drop(&object);
        self.push(stage, object, sql)
    }

    fn schemas(&mut self, from: &Catalog) {
        let new: Vec<Schema> = self
            .to
            .schemas
            .iter()
            .filter(|schema| from.schema(&schema.name).is_none())
            .map(|schema| Schema {
                relations: Vec::new(),
                routines: Vec::new(),
                sequences: Vec::new(),
                events: Vec::new(),
                ..(**schema).clone()
            })
            .collect();
        for schema in &new {
            self.write(Stage::Schemas, |writer| writer.schemas(&[schema]));
        }
        for schema in &from.schemas {
            let object = ObjectRef::schema(schema.name.clone());
            let Some(new) = self.to.schema(&schema.name).cloned() else {
                let text = format!("Everything in {} is lost.", schema.name);
                self.drop(Stage::DropSchemas, object)
                    .warnings
                    .push(Warning::LosesData(text));
                continue;
            };
            let mut sql = String::new();
            if let Some(collation) = new
                .collation
                .as_ref()
                .filter(|_| new.collation != schema.collation)
            {
                sql += &format!(" COLLATE {collation}");
            }
            if self.change.options.include.comments && new.comment != schema.comment {
                let text = new.comment.as_deref().unwrap_or_default();
                sql += &format!(" COMMENT {}", literal(text));
            }
            if !sql.is_empty() {
                let sql = format!("ALTER DATABASE {}{sql}", quoted(&schema.name));
                self.push(Stage::Schemas, object, sql);
            }
        }
    }

    /// Whether a whole schema goes, and what is in it by itself.
    fn schema_goes(&self, name: &ObjectName) -> bool {
        self.to.schema(&name.schema).is_none()
    }

    fn relations(&mut self, from: &Catalog) {
        let (old, to) = (self.old.clone(), self.to.clone());
        let olds: HashMap<ObjectName, &Relation> = all(&old, &to).into_iter().collect();
        let news: HashMap<ObjectName, &Relation> = all(&to, &old).into_iter().collect();
        let raws: Vec<(ObjectName, &Relation)> = all(from, &to);
        let was: HashMap<ObjectName, (ObjectName, &Relation)> = raws
            .iter()
            .map(|(name, relation)| (self.names.relation(name), (name.clone(), *relation)))
            .collect();
        // A table and a view of the same name have nothing in common.
        let stays = |name: &ObjectName| match (olds.get(name), news.get(name)) {
            (Some(old), Some(new)) => is_view(old) == is_view(new),
            _ => false,
        };

        let pair = |name: &ObjectName| {
            let (was, raw) = was.get(name)?;
            Some(Pair {
                names: &self.names,
                was: was.clone(),
                old: olds.get(name)?,
                raw,
                new: news.get(name)?,
                is_maria: self.is_maria,
                copies_online: self.is_maria && self.change.options.major >= 11,
                comments: self.change.options.include.comments,
            })
        };
        let mut order: Vec<&ObjectName> = news.keys().collect();
        order.sort();
        let touched: HashMap<ObjectName, Touched> = order
            .iter()
            .filter(|name| stays(name) && !is_view(news[**name]))
            .filter_map(|name| {
                let mut touched = pair(name)?.touched();
                touched.any |= was.get(*name).is_some_and(|(was, _)| was != *name);
                Some(((*name).clone(), touched))
            })
            .collect();
        // Nothing is known about tables that weren't read, and those stay.
        let about = |name: &ObjectName| match (news.get(name), olds.get(name)) {
            (None, None) => Some(Touched::default()),
            _ => touched.get(name).cloned(),
        };
        // Names of keys and checks are unique within a schema.
        let mut owners: HashMap<(String, String), HashSet<ObjectName>> = HashMap::new();
        for (name, relation) in olds.iter().chain(&news) {
            let checks = relation.constraints.iter();
            let checks = checks.filter(|c| c.kind == ConstraintKind::Check && !self.is_maria);
            let keys = relation.foreign_keys.iter().map(|key| &key.name);
            for own in checks.map(|check| &check.name).chain(keys) {
                let place = (name.schema.clone(), own.to_lowercase());
                owners.entry(place).or_default().insert(name.clone());
            }
        }
        let is_shared = |table: &ObjectName, name: &str| {
            let place = (table.schema.clone(), name.to_lowercase());
            !name.is_empty() && owners.get(&place).is_some_and(|tables| tables.len() > 1)
        };

        let mut changes: Vec<(ObjectName, Changes)> = Vec::new();
        for name in &order {
            if !touched.contains_key(*name) {
                continue;
            }
            let Some(pair) = pair(name) else { continue };
            let referring: Vec<&ForeignKey> = olds
                .values()
                .flat_map(|table| &table.foreign_keys)
                .filter(|key| key.references == **name)
                .collect();
            let is_taken = |own: &str| is_shared(name, own);
            changes.push((
                (*name).clone(),
                pair.changes(name, &about, &referring, &is_taken),
            ));
        }

        // What goes.
        let mut gone: Vec<(ObjectName, ObjectRef, &Relation)> = raws
            .iter()
            .filter(|(name, _)| !stays(&self.names.relation(name)))
            .filter(|(name, _)| !self.schema_goes(name))
            .map(|(name, relation)| (name.clone(), relation_ref(relation, name), *relation))
            .collect();
        gone.sort_by(|a, b| a.0.cmp(&b.0));
        // Those that others refer to go last.
        let places: HashMap<&ObjectName, usize> = gone
            .iter()
            .enumerate()
            .map(|(ix, (name, ..))| (name, ix))
            .collect();
        let needs: Vec<Vec<usize>> = gone
            .iter()
            .map(|(name, ..)| {
                let others = gone.iter().enumerate();
                others
                    .filter(|(_, (_, _, other))| {
                        other.foreign_keys.iter().any(|key| key.references == *name)
                    })
                    .map(|(ix, _)| ix)
                    .filter(|ix| places.get(name) != Some(ix))
                    .collect()
            })
            .collect();
        let order_of_drops = order::order(&needs, |_, _| true);
        let mut drops = Vec::new();
        for ix in order_of_drops.nodes {
            let (name, object, relation) = &gone[ix];
            // Two that refer to each other let go first.
            if order_of_drops.deferred.contains(&ix) {
                for (other, other_ref, table) in &gone {
                    let keys = table.foreign_keys.iter();
                    for key in keys.filter(|key| key.references == *name && other != name) {
                        let sql = format!(
                            "ALTER TABLE {} DROP FOREIGN KEY {}",
                            qualified(other),
                            quoted(&key.name)
                        );
                        if !drops.iter().any(|(_, _, known, _)| *known == sql) {
                            drops.push((Stage::Keys, other_ref.clone(), sql, None));
                        }
                    }
                }
            }
            let checks = relation.constraints.iter();
            let checks = checks.filter(|c| c.kind == ConstraintKind::Check && !self.is_maria);
            let mut names = checks
                .map(|check| &check.name)
                .chain(relation.foreign_keys.iter().map(|key| &key.name));
            let is_wanted = news.contains_key(name)
                || self.new_sequence(name)
                || names.any(|own| is_shared(name, own));
            let stage = match is_wanted {
                true => Stage::InTheWay,
                false => Stage::Drops,
            };
            let warning = (!is_view(relation))
                .then(|| Warning::LosesData(format!("All rows of {name} are lost.")));
            drops.push((stage, object.clone(), super::drop(object), warning));
        }
        for (stage, object, sql, warning) in drops {
            self.push(stage, object, sql).warnings.extend(warning);
        }

        self.rename(&raws, from, &news, &mut changes);
        let kept: Vec<_> = raws
            .iter()
            .filter(|(name, _)| news.contains_key(&self.names.relation(name)))
            .cloned()
            .collect();
        self.rights(&kept);
        for (name, changes) in changes {
            self.table(&name, changes, &olds, &news);
        }
        self.create(&olds, &news, &stays);
        self.views(&olds, &news, &stays);
        for name in order {
            let old = olds.get(name).filter(|_| stays(name));
            let moved = was
                .get(name)
                .is_some_and(|(was, _)| was.schema != name.schema);
            let old_triggers = old.map_or(&[][..], |old| &old.triggers);
            self.triggers(name, old_triggers, &news[name].triggers, moved);
        }
    }

    /// Names each definer for something empty first. Only some users may do that
    /// for others, and once a table has its new name it would be too late to
    /// find out: what uses the old one would stay broken.
    fn try_definers(&mut self, from: &Catalog) {
        let renames = self.change.renames;
        if renames.objects.is_empty() && renames.columns.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        let mut trials = Vec::new();
        let mut steps: Vec<_> = self.steps.iter().collect();
        // What has a trial already doesn't need another one.
        steps.sort_by_key(|(stage, ..)| *stage != Stage::Trials);
        for (stage, step, _) in steps {
            let object = &step.step.object;
            let Some(definer) = definer_in(&step.step.sql) else {
                continue;
            };
            let place = match object.kind {
                ObjectKind::Trigger => self.was(&object.name),
                _ => named(&object.name.schema, ""),
            };
            let Some(schema) = from.schema(&place.schema) else {
                continue;
            };
            if object.kind == ObjectKind::Trigger && schema.relation(&place.name).is_none() {
                continue;
            }
            let is_new = seen.insert((definer, object.kind, place.clone()));
            if !is_new || *stage == Stage::Trials {
                continue;
            }
            let has = |name: &str, other: &str| name.to_lowercase() == other.to_lowercase();
            let trial =
                objects::free_name(&named(&place.schema, "trial"), |name| {
                    let name = &name.name;
                    schema.relations.iter().any(|r| {
                        has(&r.name, name) || r.triggers.iter().any(|t| has(&t.name, name))
                    }) || schema.sequences.iter().any(|s| has(&s.name, name))
                        || schema.routines.iter().any(|r| has(&r.name, name))
                        || schema.events.iter().any(|e| has(&e.name, name))
                });
            let own = qualified(&trial);
            let rest = match object.kind {
                ObjectKind::Relation(_) => format!("VIEW {own} AS\nSELECT 1 AS `x`"),
                ObjectKind::Trigger => format!(
                    "TRIGGER {own} BEFORE INSERT ON {}\nFOR EACH ROW BEGIN END",
                    qualified(&place)
                ),
                ObjectKind::Event => {
                    format!("EVENT {own} ON SCHEDULE EVERY 1 YEAR DISABLE\nDO BEGIN END")
                }
                ObjectKind::Routine(RoutineKind::Procedure) => {
                    format!("PROCEDURE {own}()\nBEGIN END")
                }
                ObjectKind::Routine(_) => {
                    format!("FUNCTION {own}() RETURNS int DETERMINISTIC\nRETURN 1")
                }
                _ => continue,
            };
            let object = match object.kind {
                ObjectKind::Trigger => {
                    ObjectRef::new(object.kind, place.clone()).with_detail(&trial.name)
                }
                ObjectKind::Routine(_) => ObjectRef::new(object.kind, trial).with_detail(""),
                kind => ObjectRef::new(kind, trial),
            };
            let create = format!("CREATE DEFINER={definer} {rest}");
            let note = "Only to see whether this user may do that for the definer.";
            let create = PlanStep::new(object.clone(), create)
                .warn(Warning::Note(note.into()))
                .session();
            let drop = PlanStep::new(object.clone(), super::drop(&object)).session();
            trials.push((Stage::Trials, create, Settings::new()));
            trials.push((Stage::Trials, drop, Settings::new()));
        }
        self.steps.extend(trials);
    }

    fn new_sequence(&self, name: &ObjectName) -> bool {
        let schema = self.to.schema(&name.schema);
        schema.is_some_and(|schema| schema.sequence(&name.name).is_some())
    }

    /// All renames in one statement, which either happens or doesn't. If there
    /// is only one, the table can take it along with its other changes.
    fn rename(
        &mut self,
        raws: &[(ObjectName, &Relation)],
        from: &Catalog,
        news: &HashMap<ObjectName, &Relation>,
        changes: &mut [(ObjectName, Changes)],
    ) {
        let sequences = from.schemas.iter().flat_map(|schema| {
            let sequences = schema.sequences.iter();
            sequences.map(|sequence| {
                let name = named(&schema.name, &sequence.name);
                let object = ObjectRef::new(ObjectKind::Sequence, name.clone());
                (name, object)
            })
        });
        let relations = raws
            .iter()
            .filter(|(name, relation)| {
                let new = self.names.relation(name);
                // A view can't move to another schema.
                let moves = is_view(relation) && new.schema != name.schema;
                news.contains_key(&new) && !moves
            })
            .map(|(name, relation)| (name.clone(), relation_ref(relation, name)));
        let everything: Vec<(ObjectName, ObjectRef)> = relations.chain(sequences).collect();
        let taken: HashSet<ObjectName> = everything.iter().map(|(name, _)| name.clone()).collect();
        let mut open: Vec<(ObjectName, ObjectName, ObjectRef)> = everything
            .into_iter()
            .map(|(name, object)| (name.clone(), self.names.relation(&name), object))
            .filter(|(old, new, _)| old != new)
            .collect();
        // MariaDB can leave the whole old table behind if it copies one and
        // renames it at once.
        if !self.is_maria
            && let [(old, new, _)] = open.as_slice()
            && !taken.contains(new)
            && let Some((_, changes)) = changes.iter_mut().find(|(name, _)| name == new)
            && changes.first.is_empty()
            && changes.renames.is_empty()
            && changes.partitions.is_none()
            && changes.partitions_alone.is_none()
            && !changes.main.is_empty()
            && old.schema == new.schema
        {
            changes.renamed_from = Some(old.clone());
            return;
        }
        let Some((.., object)) = open.first().cloned() else {
            return;
        };
        let mut parts = Vec::new();
        let write = |old: &ObjectName, new: &ObjectName| {
            format!("{} TO {}", qualified(old), qualified(new))
        };
        while !open.is_empty() {
            let free = open
                .iter()
                .position(|(_, new, _)| !open.iter().any(|(old, ..)| old == new));
            match free {
                Some(ix) => {
                    let (old, new, _) = open.remove(ix);
                    parts.push(write(&old, &new));
                }
                // A circle opens if one of them steps aside.
                None => {
                    let old = open[0].0.clone();
                    let aside = objects::free_name(&old, |name| {
                        taken.contains(name) || news.contains_key(name)
                    });
                    parts.push(write(&old, &aside));
                    open[0].0 = aside;
                }
            }
        }
        let sql = format!("RENAME TABLE {}", parts.join(",\n  "));
        let step = self.push(Stage::Renames, object, sql);
        step.warnings.push(Warning::Note(RENAMED.into()));
    }

    /// Rights on a table, view, or column stay with the old name.
    fn rights(&mut self, raws: &[(ObjectName, &Relation)]) {
        for (was, relation) in raws {
            let name = self.names.relation(was);
            // One that moves is made anew, with its rights.
            if is_view(relation) && name.schema != was.schema {
                continue;
            }
            let mut own = Relation {
                name: name.name.clone(),
                kind: relation.kind,
                ..Relation::default()
            };
            if name != *was {
                own.privileges.clone_from(&relation.privileges);
            }
            for column in &relation.columns {
                let new = self.names.column(was, &column.name);
                if name != *was || new != column.name {
                    own.columns.push(Column {
                        name: new,
                        privileges: column.privileges.clone(),
                        ..Column::default()
                    });
                }
            }
            self.write(Stage::Privileges, |writer| writer.reactions(&name, &own));
        }
    }

    fn table(
        &mut self,
        name: &ObjectName,
        changes: Changes,
        olds: &HashMap<ObjectName, &Relation>,
        news: &HashMap<ObjectName, &Relation>,
    ) {
        let (old, new) = (olds[name], news[name]);
        let object = relation_ref(new, name);
        let mut settings = Settings::new();
        let defaults = |table: &Relation| {
            let mut defaults = table.columns.iter().filter_map(|c| c.default.as_deref());
            defaults.any(super::has_zero_date)
        };
        if defaults(old) || defaults(new) {
            settings.push((
                "sql_mode".into(),
                "ALLOW_INVALID_DATES,NO_ENGINE_SUBSTITUTION,STRICT_ALL_TABLES".into(),
            ));
        }
        if old.options.iter().any(|option| option == super::VERSIONED) {
            // Otherwise the server refuses, since the history changes as well.
            settings.push(("system_versioning_alter_history".into(), "KEEP".into()));
        }
        let Changes {
            first,
            renames,
            main,
            partitions,
            partitions_alone,
            last,
            mut reopens,
            renamed_from,
        } = changes;
        let was = self.was(name);
        let mut write =
            |stage: Stage, name: &ObjectName, clauses: Vec<Clause>, end: Option<Clause>| {
                if clauses.is_empty() && end.is_none() {
                    return;
                }
                if reopens && matches!(stage, Stage::Columns | Stage::Alter) {
                    reopens = false;
                    // This only means something for other engines, and takes no
                    // more than the right to change the table.
                    let sql = format!("ALTER TABLE {} ENABLE KEYS", qualified(name));
                    let step = PlanStep::new(object.clone(), sql).session();
                    self.steps.push((stage, step, Settings::new()));
                }
                let mut sql = format!("ALTER TABLE {}", qualified(name));
                let mut parts: Vec<String> =
                    clauses.iter().map(|clause| clause.sql.clone()).collect();
                if stage == Stage::Alter && renamed_from.is_some() {
                    parts.push(format!("RENAME TO {}", qualified(&object.name)));
                }
                let is_short = parts.len() == 1 && end.is_none();
                sql += if is_short { " " } else { "\n  " };
                sql += &parts.join(",\n  ");
                if let Some(end) = &end {
                    if !parts.is_empty() {
                        sql += "\n  ";
                    }
                    sql += &end.sql;
                }
                let mut step = PlanStep::new(object.clone(), sql);
                let all = clauses.iter().chain(&end);
                let copies = all.clone().any(|clause| clause.cost.copies);
                let blocks = all.clone().any(|clause| clause.cost.blocks);
                for warning in all.flat_map(|clause| &clause.warnings) {
                    if !step.warnings.contains(warning) {
                        step.warnings.push(warning.clone());
                    }
                }
                if copies {
                    step.warnings.push(Warning::Copies { blocks });
                } else if blocks {
                    step.warnings.push(Warning::BlocksWrites);
                }
                if stage == Stage::Alter && renamed_from.is_some() {
                    step.warnings.push(Warning::Note(RENAMED.into()));
                }
                self.steps.push((stage, step, settings.clone()));
            };
        write(Stage::Keys, &was, first, None);
        write(Stage::Columns, name, renames, None);
        let main_name = renamed_from.as_ref().unwrap_or(name);
        write(Stage::Alter, main_name, main, partitions);
        write(
            Stage::Alter,
            name,
            partitions_alone.into_iter().collect(),
            None,
        );
        write(Stage::ForeignKeys, name, last, None);
    }

    /// The name something had before.
    fn was(&self, new: &ObjectName) -> ObjectName {
        let mut renames = self.change.renames.objects.iter();
        let found = renames.find(|(old, name)| {
            name == new && matches!(old.kind, ObjectKind::Relation(_) | ObjectKind::Sequence)
        });
        found.map_or_else(|| new.clone(), |(old, _)| old.name.clone())
    }

    fn create(
        &mut self,
        olds: &HashMap<ObjectName, &Relation>,
        news: &HashMap<ObjectName, &Relation>,
        stays: &dyn Fn(&ObjectName) -> bool,
    ) {
        let mut created: Vec<(&ObjectName, &Relation)> = news
            .iter()
            .filter(|(name, relation)| !stays(name) && !is_view(relation))
            .map(|(name, relation)| (name, *relation))
            .collect();
        created.sort_by_key(|(name, _)| *name);
        let places: HashMap<&ObjectName, usize> = created
            .iter()
            .enumerate()
            .map(|(ix, (name, _))| (*name, ix))
            .collect();
        let needs: Vec<Vec<usize>> = created
            .iter()
            .enumerate()
            .map(|(ix, (_, table))| {
                let targets = table.foreign_keys.iter().map(|key| &key.references);
                let targets = targets.filter_map(|target| places.get(target).copied());
                targets.filter(|target| *target != ix).collect()
            })
            .collect();
        let mut done: HashSet<&ObjectName> = HashSet::new();
        for ix in order::order(&needs, |_, _| true).nodes {
            let (name, table) = created[ix];
            done.insert(name);
            let mut table = table.clone();
            let is_ready = |key: &ForeignKey| {
                done.contains(&key.references)
                    || !news.contains_key(&key.references)
                    // The others have their final form by now.
                    || olds.contains_key(&key.references) && stays(&key.references)
            };
            let (now, later): (Vec<_>, Vec<_>) = table.foreign_keys.into_iter().partition(is_ready);
            table.foreign_keys = now;
            table.triggers = Vec::new();
            self.write(Stage::Create, |writer| {
                writer.table(name, &table, true);
                writer.reactions(name, &table);
            });
            if !later.is_empty() {
                let keys: Vec<_> = later
                    .iter()
                    .map(|key| {
                        format!(
                            "ADD {}{}",
                            super::constraint_name(&key.name),
                            key.definition
                        )
                    })
                    .collect();
                let sql = format!("ALTER TABLE {}\n  {}", qualified(name), keys.join(",\n  "));
                self.push(Stage::ForeignKeys, relation_ref(&table, name), sql);
            }
        }
    }

    fn views(
        &mut self,
        olds: &HashMap<ObjectName, &Relation>,
        news: &HashMap<ObjectName, &Relation>,
        stays: &dyn Fn(&ObjectName) -> bool,
    ) {
        let mut views: Vec<(&ObjectName, &Relation)> = news
            .iter()
            .filter(|(_, relation)| is_view(relation))
            .map(|(name, view)| (name, *view))
            .collect();
        views.sort_by_key(|(name, _)| *name);
        let places: HashMap<&ObjectName, usize> = views
            .iter()
            .enumerate()
            .map(|(ix, (name, _))| (*name, ix))
            .collect();
        let needs: Vec<Vec<usize>> = views
            .iter()
            .map(|(_, view)| {
                let needs = view.depends_on.iter().map(|object| &object.name);
                needs.filter_map(|name| places.get(name).copied()).collect()
            })
            .collect();
        let options = self.change.options.include;
        for ix in order::order(&needs, |_, _| true).nodes {
            let (name, view) = views[ix];
            // One that moves to another schema is made anew there.
            let was = self.was(name);
            let old = olds
                .get(name)
                .filter(|_| stays(name) && was.schema == name.schema);
            let columns = |view: &Relation| -> Vec<String> {
                view.columns.iter().map(|c| c.name.clone()).collect()
            };
            let is_same = old.is_some_and(|old| {
                old.definition == view.definition
                    && old.options == view.options
                    && (old.owner == view.owner || !options.owners)
                    && columns(old) == columns(view)
            });
            if is_same {
                continue;
            }
            let start = self.steps.len();
            self.write(Stage::Views, |writer| {
                let _ = writer.view(name, view);
                if old.is_none() {
                    writer.reactions(name, view);
                }
            });
            if old.is_some()
                && let Some((_, step, _)) = self.steps.get_mut(start)
            {
                step.step.sql = step.step.sql.replacen("CREATE ", "CREATE OR REPLACE ", 1);
            } else if was.schema != name.schema && was != *name {
                self.drop(Stage::Drops, relation_ref(view, &was));
            }
        }
    }

    fn triggers(&mut self, table: &ObjectName, old: &[Trigger], new: &[Trigger], moved: bool) {
        let bare = self.change.options.include.owners;
        let text = |trigger: &Trigger| match bare {
            true => trigger.definition.clone(),
            false => without_definer(&trigger.definition),
        };
        let new: Vec<Trigger> = new
            .iter()
            .map(|trigger| {
                let name = named(&table.schema, &trigger.name);
                Trigger {
                    // It can have another name by now.
                    definition: renamed(&text(trigger), &name),
                    ..trigger.clone()
                }
            })
            .collect();
        let old: Vec<Trigger> = old
            .iter()
            .map(|trigger| Trigger {
                definition: text(trigger),
                ..trigger.clone()
            })
            .collect();
        let was = self.was(table);
        let object = |table: &ObjectName, name: &str| {
            ObjectRef::new(ObjectKind::Trigger, table.clone()).with_detail(name)
        };
        // Nothing else moves a trigger to another schema.
        let old: Vec<Trigger> = match moved {
            false => old,
            true => {
                for trigger in &old {
                    self.drop(Stage::Triggers, object(&was, &trigger.name))
                        .warnings
                        .push(Warning::Note(
                            "It is created again once the table has moved.".into(),
                        ));
                }
                Vec::new()
            }
        };
        for trigger in &old {
            if !new.iter().any(|other| other.name == trigger.name) {
                self.drop(Stage::Triggers, object(&was, &trigger.name));
            }
        }
        for (step, settings) in objects::triggers(table, &old, &new, self.is_maria) {
            self.steps.push((Stage::Reactions, step, settings));
        }
    }

    fn sequences(&mut self, from: &Catalog) {
        let (old, to) = (self.old.clone(), self.to.clone());
        for schema in &to.schemas {
            for new in &schema.sequences {
                let name = named(&schema.name, &new.name);
                let known = old.schema(&schema.name).and_then(|s| s.sequence(&new.name));
                let object = ObjectRef::new(ObjectKind::Sequence, name.clone());
                let Some(known) = known else {
                    self.write(Stage::Sequences, |writer| writer.sequence(&name, new));
                    continue;
                };
                let mut sql = String::new();
                if known.type_name != new.type_name {
                    sql += &format!(" AS {}", new.type_name);
                }
                for (word, was, is) in [
                    ("INCREMENT BY", known.increment, new.increment),
                    ("MINVALUE", known.min, new.min),
                    ("MAXVALUE", known.max, new.max),
                    ("START WITH", known.start, new.start),
                    ("CACHE", known.cache, new.cache),
                ] {
                    if was != is {
                        sql += &format!(" {word} {is}");
                    }
                }
                if known.cycles != new.cycles {
                    sql += if new.cycles { " CYCLE" } else { " NOCYCLE" };
                }
                if !sql.is_empty() {
                    let sql = format!("ALTER SEQUENCE {}{sql}", qualified(&name));
                    self.push(Stage::Sequences, object.clone(), sql);
                }
                if self.change.options.include.comments && known.comment != new.comment {
                    let text = literal(new.comment.as_deref().unwrap_or_default());
                    let sql = format!("ALTER TABLE {} COMMENT={text}", qualified(&name));
                    self.push(Stage::Sequences, object, sql);
                }
            }
        }
        for schema in &from.schemas {
            for sequence in &schema.sequences {
                let name = named(&schema.name, &sequence.name);
                let new = self.names.relation(&name);
                if self.new_sequence(&new) || self.schema_goes(&name) {
                    continue;
                }
                let is_wanted = to.relation(&name).is_some();
                let stage = match is_wanted {
                    true => Stage::InTheWay,
                    false => Stage::Drops,
                };
                self.drop(stage, ObjectRef::new(ObjectKind::Sequence, name));
            }
        }
    }

    fn routines(&mut self, from: &Catalog) {
        let (old, to) = (self.old.clone(), self.to.clone());
        let options = self.change.options.include;
        let find = |catalog: &Catalog, schema: &str, kind: RoutineKind, name: &str| {
            let schema = catalog.schema(schema)?;
            let mut routines = schema.routines.iter();
            let found = routines.find(|other| {
                other.kind == kind && other.name.to_lowercase() == name.to_lowercase()
            });
            found.cloned()
        };
        let mut kept: HashSet<(RoutineKind, ObjectName)> = HashSet::new();
        for schema in to.schemas.iter().filter(|schema| schema.loaded) {
            for new in &schema.routines {
                let name = named(&schema.name, &new.name);
                let mut renames = self.change.renames.objects.iter();
                let was = renames
                    .find(|(old, to)| old.kind == ObjectKind::Routine(new.kind) && *to == name)
                    .map_or(&name, |(old, _)| &old.name);
                let before = find(from, &was.schema, new.kind, &was.name);
                let after = find(&old, &schema.name, new.kind, &new.name);
                let (Some(before), Some(after)) = (before, after) else {
                    self.write(Stage::Routines, |writer| {
                        let _ = writer.routine(&name, new);
                    });
                    continue;
                };
                kept.insert((new.kind, was.clone()));
                let steps = objects::replace_routine(&Replace {
                    was,
                    old: &before,
                    // Under its new name already.
                    named: &after,
                    name: &name,
                    new,
                    options,
                    is_maria: self.is_maria,
                    is_taken: &|other| {
                        [from, &to].iter().any(|catalog| {
                            find(catalog, &other.schema, new.kind, &other.name).is_some()
                        })
                    },
                });
                for (step, settings) in steps.trial {
                    self.steps.push((Stage::Trials, step, settings));
                }
                for (step, settings) in steps.steps {
                    self.steps.push((Stage::Routines, step, settings));
                }
            }
        }
        for schema in from.schemas.iter().filter(|schema| schema.loaded) {
            for routine in &schema.routines {
                let name = named(&schema.name, &routine.name);
                let goes = !kept.contains(&(routine.kind, name.clone()))
                    && !self.schema_goes(&name)
                    && find(&to, &schema.name, routine.kind, &routine.name).is_none();
                if goes {
                    let object = ObjectRef::new(ObjectKind::Routine(routine.kind), name);
                    self.drop(Stage::Drops, object.with_detail(&routine.signature));
                }
            }
        }
    }

    fn events(&mut self, from: &Catalog) {
        let to = self.to.clone();
        let options = self.change.options.include;
        let mut kept = HashSet::new();
        for schema in to.schemas.iter().filter(|schema| schema.loaded) {
            for new in &schema.events {
                let name = named(&schema.name, &new.name);
                let mut renames = self.change.renames.objects.iter();
                let was = renames
                    .find(|(old, to)| old.kind == ObjectKind::Event && *to == name)
                    .map_or(&name, |(old, _)| &old.name);
                let before = from.schema(&was.schema).and_then(|s| s.event(&was.name));
                let Some(before) = before else {
                    self.write(Stage::Reactions, |writer| writer.event(&name, new));
                    continue;
                };
                kept.insert(was.clone());
                let steps =
                    objects::replace_event((was, before), (&name, new), options, self.is_maria);
                for (step, settings) in steps {
                    self.steps.push((Stage::Reactions, step, settings));
                }
            }
        }
        for schema in from.schemas.iter().filter(|schema| schema.loaded) {
            for event in &schema.events {
                let name = named(&schema.name, &event.name);
                if !kept.contains(&name) && !self.schema_goes(&name) {
                    self.drop(Stage::Triggers, ObjectRef::new(ObjectKind::Event, name));
                }
            }
        }
    }
}
