//! Views, routines, triggers, and rules that somebody edits as text.

use super::{
    ChangeOptions, Changed, DdlWriter, Plan, PlanStep, Renames, design::put, edit::edit_table,
};
use crate::{Dialect, catalog::*};

/// What the first words of a `CREATE` statement say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextHeader {
    /// What it creates. The schema is empty if it isn't written. A trigger or
    /// rule stands under the name of its table, and a routine has the types
    /// of its arguments with it.
    pub object: ObjectRef,
    /// Where `OR REPLACE` goes if it isn't there.
    pub replace_at: usize,
    pub or_replace: bool,
}

/// A definition that somebody has written.
#[derive(Clone, Copy)]
pub struct TextChange<'a> {
    /// What was opened, and the catalog it is in. `None` for something new.
    pub old: Option<(&'a Catalog, &'a ObjectRef)>,
    /// What the text creates, with its schema.
    pub object: &'a ObjectRef,
    pub sql: &'a str,
    pub options: &'a ChangeOptions,
}

/// How to save a definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPlan {
    pub plan: Plan,
    /// What to do if the server says that the definition can't be replaced:
    /// drops the object and what needs it, and creates all of it again.
    pub otherwise: Option<Plan>,
    /// What there is afterwards.
    pub object: ObjectRef,
}

/// Whether [`definition`] and [`save_text`] work for objects of this kind.
pub fn has_text(kind: ObjectKind) -> bool {
    matches!(
        kind,
        ObjectKind::Relation(RelationKind::View | RelationKind::MaterializedView)
            | ObjectKind::Routine(
                RoutineKind::Function | RoutineKind::Procedure | RoutineKind::Window
            )
            | ObjectKind::Trigger
            | ObjectKind::Rule
            | ObjectKind::Event
    )
}

/// A routine with the types of its arguments as the server writes them. In a
/// text somebody can have called them `INT` or `DEC(5)`.
pub fn as_known(ddl: &dyn DdlWriter, catalog: &Catalog, object: ObjectRef) -> ObjectRef {
    let Some(schema) = catalog.schema(&object.name.schema) else {
        return object;
    };
    let ObjectKind::Routine(_) = object.kind else {
        return object;
    };
    let signature = object.detail.as_deref();
    let is_there = schema.routine(
        object.kind,
        &object.name.name,
        signature.unwrap_or_default(),
    );
    if is_there.is_some() {
        return object;
    }
    let types = signature_types(ddl, signature);
    let known = schema.routines.iter().find(|routine| {
        ObjectKind::Routine(routine.kind) == object.kind
            && routine.name == object.name.name
            && (!ddl.features().overloads
                || signature_types(ddl, Some(&routine.signature)) == types)
    });
    match known {
        Some(routine) => ObjectRef {
            detail: Some(routine.signature.clone()),
            ..object
        },
        None => object,
    }
}

/// The statement that creates an object, ready to be edited.
pub fn definition(ddl: &dyn DdlWriter, catalog: &Catalog, object: &ObjectRef) -> Option<String> {
    let options = super::Options {
        owners: false,
        privileges: false,
        // Some databases have them as a part of the statement. Saving a text
        // that leaves them out would delete them.
        comments: true,
    };
    let script = ddl.create(catalog, object, options)?;
    // Others set the session up for it.
    let mut steps = script.steps.into_iter();
    let step = steps.find(|step| !step.sql.starts_with("SET "))?;
    let sql = step.sql;
    let sql = sql.trim_end();
    Some(format!(
        "{sql}{}",
        if sql.ends_with(';') { "" } else { ";" }
    ))
}

/// Finds out how to save `text` as the definition of an object. `old` is what
/// was opened, `None` for something new. The error is ready to show.
pub fn save_text(
    dialect: &dyn Dialect,
    ddl: &dyn DdlWriter,
    old: Option<(&Catalog, &ObjectRef)>,
    text: &str,
    options: &ChangeOptions,
) -> Result<TextPlan, String> {
    let statements = dialect.split(text);
    let [statement] = statements.as_slice() else {
        return Err(match statements.is_empty() {
            true => "There is nothing to save.",
            false => "Only one statement can be saved here. Use a query for more.",
        }
        .into());
    };
    let sql = text[statement.range.clone()]
        .trim_end()
        .trim_end_matches(';')
        .trim_end();
    let header = ddl.text_header(sql).ok_or(
        "This has to be one CREATE statement for a view, function, procedure, trigger, event, or rule.",
    )?;
    let mut object = header.object.clone();
    if object.name.schema.is_empty() {
        object.name.schema = match old {
            Some((_, old)) => old.name.schema.clone(),
            None => return Err("Write the schema before the name, such as public.name.".into()),
        };
    }
    let step = |object: &ObjectRef, sql: &str| PlanStep::new(object.clone(), sql);
    let family = |kind: ObjectKind| match kind {
        ObjectKind::Routine(_) => 0,
        ObjectKind::Relation(_) => 1,
        ObjectKind::Trigger => 2,
        ObjectKind::Event => 3,
        _ => 4,
    };
    if let Some((_, old)) = old
        && family(object.kind) != family(old.kind)
    {
        return Err(format!(
            "This was opened as a {}, so it can't be saved as a {}.",
            old.kind.label(),
            object.kind.label()
        ));
    }
    let change = TextChange {
        old,
        object: &object,
        sql,
        options,
    };
    if let Some(plan) = ddl.save_text(&change) {
        return plan.map(|plan| TextPlan {
            plan,
            otherwise: None,
            object,
        });
    }
    let Some((catalog, old)) = old else {
        return Ok(TextPlan {
            plan: Plan {
                steps: vec![step(&object, sql)],
                delimiter: None,
            },
            otherwise: None,
            object,
        });
    };
    let mut options = options.clone();
    if matches!(object.kind, ObjectKind::Trigger | ObjectKind::Rule) {
        let replaces = object == *old && (object.kind == ObjectKind::Rule || options.major >= 14);
        if replaces {
            let mut steps = vec![step(&object, &or_replace(sql, &header))];
            // Replacing one turns it on again.
            let bare = super::Options {
                owners: false,
                privileges: false,
                comments: false,
            };
            let script = ddl.create(catalog, old, bare).unwrap_or_default();
            let others = script.steps.into_iter().skip(1);
            steps.extend(others.map(|step| PlanStep::new(step.object, step.sql)));
            return Ok(TextPlan {
                plan: Plan {
                    steps,
                    delimiter: None,
                },
                otherwise: None,
                object,
            });
        }
        let to = with_part(catalog, old, &object, sql).ok_or("It isn't there any longer.")?;
        let changed = Changed {
            from: catalog.clone(),
            to,
            renames: Renames::default(),
        };
        let plan = changed.plan(ddl, &options).unwrap_or_default();
        return Ok(TextPlan {
            plan,
            otherwise: None,
            object,
        });
    }

    let same_signature = match (object.kind, old.kind) {
        (ObjectKind::Routine(new), ObjectKind::Routine(kind)) => {
            let is_same = signature_types(ddl, object.detail.as_deref())
                == signature_types(ddl, old.detail.as_deref());
            let is_procedure = |kind| kind == RoutineKind::Procedure;
            if is_same {
                // As the server writes it.
                object.detail.clone_from(&old.detail);
            }
            if is_procedure(new) == is_procedure(kind) {
                // The text doesn't say that it is a window function first.
                object.kind = old.kind;
            }
            is_same && object.kind == old.kind
        }
        (new, old) => new == old,
    };
    let is_materialized = object.kind == ObjectKind::Relation(RelationKind::MaterializedView);
    let renames = match object.name != old.name {
        true => Renames {
            objects: vec![(old.clone(), object.name.clone())],
            ..Renames::default()
        },
        false => Renames::default(),
    };
    let named = match renames.is_empty() {
        true => catalog.clone(),
        false => ddl.rename(catalog, &renames),
    };

    // All of it, with everything that needs the object.
    let to = match same_signature {
        true => named.clone(),
        false => {
            // What needs it goes by the new name already.
            let renamed = ObjectRef {
                name: object.name.clone(),
                ..old.clone()
            };
            with_object(&named, &renamed, &object).ok_or("It isn't there any longer.")?
        }
    };
    options.texts = vec![(object.clone(), sql.to_owned())];
    options.recreate = vec![old.clone(), object.clone()];
    let whole = Changed {
        from: catalog.clone(),
        to,
        // With other arguments it isn't the same function any longer.
        renames: match same_signature {
            true => renames.clone(),
            false => Renames::default(),
        },
    };
    let whole = whole.plan(ddl, &options).unwrap_or_default();
    if !same_signature || is_materialized {
        return Ok(TextPlan {
            plan: whole,
            otherwise: None,
            object,
        });
    }
    let mut plan = Plan::default();
    if !renames.is_empty() {
        let changed = Changed {
            from: catalog.clone(),
            to: named,
            renames,
        };
        options.texts.clear();
        options.recreate.clear();
        plan = changed.plan(ddl, &options).unwrap_or_default();
    }
    plan.steps.push(step(&object, &or_replace(sql, &header)));
    Ok(TextPlan {
        plan,
        otherwise: Some(whole),
        object,
    })
}

/// Where an error in a step is in the text it was made from.
pub fn place_in_text(text: &str, step: &str, offset: usize) -> Option<usize> {
    let end = text.trim_end().trim_end_matches(';').trim_end().len();
    let offset = offset.min(step.len());
    // Only the first words can differ, so it is counted from the end.
    let same = text[..end]
        .bytes()
        .rev()
        .zip(step.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let behind = step.len() - offset;
    (same > 0 && behind <= same).then(|| end - behind)
}

fn or_replace(sql: &str, header: &TextHeader) -> String {
    match header.or_replace {
        true => sql.to_owned(),
        false => {
            let (start, end) = sql.split_at(header.replace_at);
            format!("{start}OR REPLACE {end}")
        }
    }
}

fn signature_types(ddl: &dyn DdlWriter, signature: Option<&str>) -> Vec<String> {
    let mut types = Vec::new();
    let (mut depth, mut start) = (0, 0);
    let mut quoted = false;
    let text = signature.unwrap_or_default();
    let mut add = |piece: &str| {
        if !piece.trim().is_empty() {
            let name = ddl.canonical_type(piece);
            // One side may have left the schema out.
            let short = match name.rfind('.') {
                Some(at) if !name[at..].contains('"') => name[at + 1..].to_owned(),
                _ => name,
            };
            types.push(short);
        }
    };
    for (at, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                add(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    add(&text[start..]);
    types
}

/// The catalog with a trigger or rule in place of another.
fn with_part(catalog: &Catalog, old: &ObjectRef, new: &ObjectRef, sql: &str) -> Option<Catalog> {
    let mut to = catalog.clone();
    let (was, is) = (old.detail.clone()?, new.detail.clone()?);
    if old.kind == ObjectKind::Trigger {
        let trigger = edit_table(&mut to, &old.name, |table| {
            let at = table.triggers.iter().position(|t| t.name == was)?;
            Some(table.triggers.remove(at))
        })??;
        edit_table(&mut to, &new.name, |table| {
            table.triggers.retain(|other| other.name != is);
            table.triggers.push(Trigger {
                name: is,
                definition: sql.to_owned(),
                ..trigger
            });
        })?;
    } else {
        let rule = edit_table(&mut to, &old.name, |table| {
            let at = table.rules.iter().position(|r| r.name == was)?;
            Some(table.rules.remove(at))
        })??;
        edit_table(&mut to, &new.name, |table| {
            table.rules.retain(|other| other.name != is);
            table.rules.push(Rule {
                name: is,
                definition: sql.to_owned(),
                ..rule
            });
        })?;
    }
    Some(to)
}

/// The catalog with a routine or view under another identity.
fn with_object(catalog: &Catalog, old: &ObjectRef, new: &ObjectRef) -> Option<Catalog> {
    let mut to = catalog.clone();
    let mut from = (**to.schema(&old.name.schema)?).clone();
    match (old.kind, new.kind) {
        (ObjectKind::Routine(_), ObjectKind::Routine(kind)) => {
            let signature = old.detail.as_deref().unwrap_or_default();
            let at = from
                .routines
                .iter()
                .position(|r| r.name == old.name.name && r.signature == signature)?;
            let mut routine = from.routines.remove(at);
            put(&mut to, from);
            routine.name.clone_from(&new.name.name);
            routine.signature = new.detail.clone().unwrap_or_default();
            routine.kind = kind;
            let mut target = (**to.schema(&new.name.schema)?).clone();
            target.routines.push(routine);
            put(&mut to, target);
        }
        (ObjectKind::Relation(_), ObjectKind::Relation(kind)) => {
            let at = from
                .relations
                .iter()
                .position(|r| r.name == old.name.name)?;
            let mut view = from.relations.remove(at);
            put(&mut to, from);
            view.name.clone_from(&new.name.name);
            view.kind = kind;
            let mut target = (**to.schema(&new.name.schema)?).clone();
            target.relations.push(view);
            put(&mut to, target);
        }
        _ => return None,
    }
    Some(to)
}
