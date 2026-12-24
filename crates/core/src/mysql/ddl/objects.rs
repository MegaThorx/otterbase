//! Exchanges routines, triggers, and events for new ones.
//!
//! MySQL can't replace a routine or trigger. It has to go before the new one
//! can come, so the new one is tried under another name first, and the old one
//! is put back if it still fails. MariaDB replaces both, and either server
//! changes an event in place.

use std::{collections::HashSet, sync::Arc};

use super::{
    Settings, Writer, alter, definer, literal, parts, project::renamed, qualified, quoted,
    table::longest_run, without_definer,
};
use crate::{
    catalog::*,
    ddl::{
        Changed, Code, Options, Plan, PlanStep, Renames, Rescue, TextChange, TextHeader, Warning,
    },
    dialect::{Token, TokenKind, tokens},
    mysql::dialect::{MySqlDialect, RULES},
    sql::analysis::{ReferenceKind, analyze},
};

type Steps = Vec<(PlanStep, Settings)>;

/// The longest name, in characters.
const MAX: usize = 64;

/// A name for something that is only there for a moment.
pub fn free_name(near: &ObjectName, is_taken: impl Fn(&ObjectName) -> bool) -> ObjectName {
    let mut number = 1;
    loop {
        let start = match number {
            1 => "otterbase ".to_owned(),
            number => format!("otterbase {number} "),
        };
        let rest = near.name.chars().take(MAX - start.chars().count());
        let name = start.chars().chain(rest).collect::<String>();
        // A name can't end with a space.
        let name = ObjectName::new(near.schema.clone(), name.trim_end());
        if !is_taken(&name) {
            return name;
        }
        number += 1;
    }
}

fn settings(list: &[String]) -> Settings {
    let list = list.iter().filter_map(|setting| setting.split_once('='));
    list.map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// Statements that set the session to what a definition needs.
fn set(list: &[String]) -> Vec<String> {
    let list = settings(list).into_iter();
    list.map(|(name, value)| format!("SET {name} = {}", literal(&value)))
        .collect()
}

/// With `OR REPLACE`, and without `IF NOT EXISTS`, which would keep the old.
fn or_replace(sql: &str) -> String {
    let Some(header) = parts::header(sql) else {
        return sql.to_owned();
    };
    let mut sql = sql.to_owned();
    if let Some(range) = header.if_not_exists {
        sql.replace_range(range.start..header.name_range.start, "");
    }
    if !header.or_replace {
        sql.insert_str(header.after_create, " OR REPLACE");
    }
    sql
}

/// Without `OR REPLACE` and `IF NOT EXISTS`, neither of which MySQL knows or
/// does any good.
fn plain_create(sql: &str) -> String {
    let Some(header) = parts::header(sql) else {
        return sql.to_owned();
    };
    let mut sql = sql.to_owned();
    if let Some(range) = header.if_not_exists {
        sql.replace_range(range.start..header.name_range.start, "");
    }
    if header.or_replace {
        let rest = sql[header.after_create..].trim_start();
        // Two words, with whatever stands between them.
        let words: Vec<Token> = tokens(rest, &RULES)
            .filter(|token| token.kind != TokenKind::Comment)
            .take(2)
            .collect();
        let end = words.last().map_or(0, |token| token.range.end);
        sql = format!("{}{}", &sql[..header.after_create], &rest[end..]);
    }
    sql
}

pub struct Replace<'a> {
    pub was: &'a ObjectName,
    pub old: &'a Routine,
    /// The old one under its new name.
    pub named: &'a Routine,
    pub name: &'a ObjectName,
    pub new: &'a Routine,
    pub options: Options,
    pub is_maria: bool,
    /// Whether there is a routine of this kind with such a name.
    pub is_taken: &'a dyn Fn(&ObjectName) -> bool,
}

fn routine_ref(name: &ObjectName, routine: &Routine) -> ObjectRef {
    ObjectRef::new(ObjectKind::Routine(routine.kind), name.clone()).with_detail(&routine.signature)
}

/// The rights somebody has on a routine, which go along with it.
fn grants(name: &ObjectName, routine: &Routine) -> Vec<PlanStep> {
    let mut writer = Writer::new(Options::default());
    writer.object = routine_ref(name, routine);
    let word = match routine.kind {
        RoutineKind::Procedure => "PROCEDURE",
        _ => "FUNCTION",
    };
    let target = format!("{word} {}", qualified(name));
    writer.privileges(&target, "", &routine.privileges);
    let steps = writer.steps.into_iter();
    steps
        .map(|(_, step, _)| PlanStep::new(step.object, step.sql))
        .collect()
}

/// The steps that exchange a routine.
#[derive(Default)]
pub struct Exchange {
    /// These leave everything as it was.
    pub trial: Steps,
    pub steps: Steps,
}

impl From<Steps> for Exchange {
    fn from(steps: Steps) -> Self {
        Self {
            steps,
            ..Self::default()
        }
    }
}

pub fn replace_routine(replace: &Replace<'_>) -> Exchange {
    let Replace {
        was,
        old,
        named,
        name,
        new,
        options,
        is_maria,
        is_taken,
    } = *replace;
    let text = |routine: &Routine| {
        let sql = routine.definition.clone().unwrap_or_default();
        match options.owners {
            true => sql,
            false => without_definer(&sql),
        }
    };
    let uncommented = |routine: &Routine| {
        let clause = routine.comment.as_deref().map(literal);
        let clause = clause.map(|text| format!("\nCOMMENT {text}"));
        let sql = text(routine);
        clause.map_or_else(|| sql.clone(), |clause| sql.replacen(&clause, "", 1))
    };
    let (before, after) = (text(named), text(new));
    // Nothing is known about one whose text can't be read.
    if after.is_empty() {
        return Exchange::default();
    }
    let is_same = (before == after || uncommented(named) == uncommented(new))
        && named.settings == new.settings;
    let object = routine_ref(name, new);
    let needs = settings(&new.settings);
    if is_same && was == name {
        if old.comment == new.comment || !options.comments {
            return Exchange::default();
        }
        let word = match new.kind {
            RoutineKind::Procedure => "PROCEDURE",
            _ => "FUNCTION",
        };
        let comment = literal(new.comment.as_deref().unwrap_or_default());
        let sql = format!("ALTER {word} {} COMMENT {comment}", qualified(name));
        return vec![(PlanStep::new(object, sql), Settings::new())].into();
    }
    if is_maria && was == name {
        let step = PlanStep::new(object, or_replace(&after));
        return vec![(step, needs)].into();
    }

    let unread = old
        .privileges
        .unread
        .then(|| Warning::Note("Rights to run it are lost, as this user can't read them.".into()));
    let mut steps = Steps::new();
    let after = plain_create(&after);
    let old_object = routine_ref(was, old);
    let mut drop_old = PlanStep::new(old_object.clone(), super::drop(&old_object));
    drop_old.warnings.extend(unread);
    if was != name {
        steps.push((PlanStep::new(object, after), needs));
        steps.extend(
            grants(name, old)
                .into_iter()
                .map(|step| (step, Settings::new())),
        );
        steps.push((drop_old, Settings::new()));
        return steps.into();
    }
    let trial = free_name(name, is_taken);
    let trial_object = routine_ref(&trial, new);
    let create_trial = PlanStep::new(trial_object.clone(), renamed(&after, &trial));
    let trial_steps = vec![
        (
            create_trial
                .warn(Warning::Note(
                    "Only to see whether the server takes the new definition.".into(),
                ))
                .session(),
            needs.clone(),
        ),
        (
            PlanStep::new(trial_object.clone(), super::drop(&trial_object)).session(),
            Settings::new(),
        ),
    ];
    steps.push((
        drop_old.warn(Warning::Note(
            "It is missing until the next step has run.".into(),
        )),
        Settings::new(),
    ));
    let mut back = set(&old.settings);
    back.push(plain_create(&old.definition.clone().unwrap_or_default()));
    back.extend(grants(was, old).into_iter().map(|step| step.step.sql));
    let mut create = PlanStep::new(object, after);
    create.rescue = Some(Rescue {
        steps: 1,
        sql: back,
    });
    steps.push((create, needs));
    steps.extend(
        grants(name, old)
            .into_iter()
            .map(|step| (step, Settings::new())),
    );
    Exchange {
        trial: trial_steps,
        steps,
    }
}

/// The definition with the definer of `old`, or with none.
fn with_definer_of(old: Option<&str>, sql: &str) -> String {
    let bare = without_definer(sql);
    let old = old.and_then(|old| {
        let start = "CREATE ".len();
        let end = old.len() - (without_definer(old).len() - start);
        old.get(start..end).filter(|definer| !definer.is_empty())
    });
    match old {
        Some(definer) => bare.replacen("CREATE ", &format!("CREATE {definer}"), 1),
        None => bare,
    }
}

/// See [`DdlWriter::keep_owners`](crate::ddl::DdlWriter::keep_owners).
pub fn keep_definers(now: &Catalog, wanted: &Catalog) -> Catalog {
    let mut wanted = wanted.clone();
    for schema in &mut wanted.schemas {
        let empty = Schema::default();
        let mut others = now.schemas.iter();
        let old = others.find(|other| other.name == schema.name);
        let old = old.map_or(&empty, |old| &**old);
        let schema = Arc::make_mut(schema);
        for routine in &mut schema.routines {
            let mut others = old.routines.iter();
            let is_it =
                |other: &&Routine| (other.kind, &other.name) == (routine.kind, &routine.name);
            let old = others.find(is_it);
            routine.owner = old.map(|old| old.owner.clone()).unwrap_or_default();
            let text = old.and_then(|old| old.definition.as_deref());
            if let Some(sql) = &mut routine.definition {
                *sql = with_definer_of(text, sql);
            }
        }
        for event in &mut schema.events {
            let old = old.events.iter().find(|other| other.name == event.name);
            event.owner = old.map(|old| old.owner.clone()).unwrap_or_default();
            event.definition =
                with_definer_of(old.map(|old| old.definition.as_str()), &event.definition);
        }
        for relation in &mut schema.relations {
            let mut others = old.relations.iter();
            let old = others.find(|other| other.name == relation.name);
            if relation.kind == RelationKind::View {
                let view = old.filter(|old| old.kind == RelationKind::View);
                relation.owner = view.map(|old| old.owner.clone()).unwrap_or_default();
            }
            for trigger in &mut relation.triggers {
                let mut others = old.into_iter().flat_map(|old| &old.triggers);
                let old = others.find(|other| other.name == trigger.name);
                trigger.definition =
                    with_definer_of(old.map(|old| old.definition.as_str()), &trigger.definition);
            }
        }
    }
    wanted
}

/// `before insert` of a trigger, in lower case.
fn moment(sql: &str) -> String {
    let Some(header) = parts::header(sql) else {
        return String::new();
    };
    let words = tokens(&sql[header.name_range.end..], &RULES);
    let words = words
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| sql[header.name_range.end..][token.range].to_ascii_lowercase())
        .take_while(|word| word != "on");
    words.collect::<Vec<_>>().join(" ")
}

/// Puts a trigger right before another one.
fn preceding(sql: &str, next: Option<&str>) -> String {
    match (parts::header(sql), next) {
        (Some(header), Some(next)) if header.order.is_none() => {
            let (head, rest) = sql.split_at(header.rest_at);
            format!("{head} PRECEDES {}{rest}", quoted(next))
        }
        _ => sql.to_owned(),
    }
}

/// `new` are all of the table in their order. Of `old`, those that go are gone
/// by now.
pub fn triggers(table: &ObjectName, old: &[Trigger], new: &[Trigger], is_maria: bool) -> Steps {
    let old: Vec<&Trigger> = old
        .iter()
        .filter(|trigger| new.iter().any(|other| other.name == trigger.name))
        .collect();
    let mut groups: Vec<(String, Vec<&Trigger>)> = Vec::new();
    for trigger in new {
        let moment = moment(&trigger.definition);
        match groups.iter_mut().find(|(known, _)| *known == moment) {
            Some((_, group)) => group.push(trigger),
            None => groups.push((moment, vec![trigger])),
        }
    }
    let mut steps = Steps::new();
    for (_, group) in &groups {
        let places: Vec<usize> = group
            .iter()
            .filter_map(|trigger| {
                old.iter().position(|other| {
                    (&other.name, &other.definition, &other.settings)
                        == (&trigger.name, &trigger.definition, &trigger.settings)
                })
            })
            .collect();
        let stays: HashSet<&str> = longest_run(&places)
            .into_iter()
            .map(|place| old[place].name.as_str())
            .collect();
        for (ix, trigger) in group.iter().enumerate() {
            if stays.contains(trigger.name.as_str()) {
                continue;
            }
            let mut later = group[ix + 1..].iter().map(|trigger| trigger.name.as_str());
            let next = later.find(|name| stays.contains(name));
            let place = old.iter().position(|other| other.name == trigger.name);
            let Some(place) = place else {
                steps.push((
                    PlanStep::new(
                        trigger_ref(table, &trigger.name),
                        preceding(&trigger.definition, next),
                    ),
                    settings(&trigger.settings),
                ));
                continue;
            };
            let before = old[place];
            let own = moment(&before.definition);
            let mut behind = old[place + 1..].iter();
            let old_next = behind.find(|other| moment(&other.definition) == own);
            steps.extend(replace_trigger(
                (table, before, old_next.map(|next| next.name.as_str())),
                (table, trigger, next),
                is_maria,
            ));
        }
    }
    steps
}

fn trigger_ref(table: &ObjectName, name: &str) -> ObjectRef {
    ObjectRef::new(ObjectKind::Trigger, table.clone()).with_detail(name)
}

/// Each with its table and the trigger it stands before.
fn replace_trigger(
    old: (&ObjectName, &Trigger, Option<&str>),
    new: (&ObjectName, &Trigger, Option<&str>),
    is_maria: bool,
) -> Steps {
    let ((old_table, before, old_next), (table, after, next)) = (old, new);
    let needs = settings(&after.settings);
    let object = trigger_ref(table, &after.name);
    let is_same = old_table == table && before.name == after.name;
    if is_maria && is_same {
        let sql = or_replace(&preceding(&after.definition, next));
        return vec![(PlanStep::new(object, sql), needs)];
    }
    let old_object = trigger_ref(old_table, &before.name);
    let drop_old = PlanStep::new(old_object.clone(), super::drop(&old_object));
    let after_sql = plain_create(&after.definition);
    // Meanwhile nobody can change rows, which would go without the trigger or
    // through two of them.
    let mut tables = vec![qualified(old_table)];
    if old_table != table {
        tables.push(qualified(table));
    }
    let tables: Vec<_> = tables.iter().map(|name| format!("{name} WRITE")).collect();
    let lock = PlanStep::new(object.clone(), format!("LOCK TABLES {}", tables.join(", ")));
    let unlock = PlanStep::new(object.clone(), "UNLOCK TABLES");
    let mut steps: Steps = vec![(lock.session(), Settings::new())];
    if before.name != after.name || old_table.schema != table.schema {
        // Another name leaves room for both.
        steps.push((PlanStep::new(object, preceding(&after_sql, next)), needs));
        steps.push((drop_old, Settings::new()));
    } else {
        let own = ObjectName::new(table.schema.clone(), after.name.clone());
        let trial = free_name(&own, |name| {
            [&before.name, &after.name].contains(&&name.name)
        });
        let trial_object = trigger_ref(table, &trial.name);
        let drop_trial = super::drop(&trial_object);
        steps.push((
            PlanStep::new(trial_object.clone(), renamed(&after_sql, &trial)).warn(Warning::Note(
                "Only to see whether the server takes the new definition.".into(),
            )),
            needs.clone(),
        ));
        let mut drop_old = drop_old;
        drop_old.rescue = Some(Rescue {
            steps: 1,
            sql: vec![drop_trial.clone()],
        });
        steps.push((drop_old, Settings::new()));
        let mut back = set(&before.settings);
        back.push(preceding(&plain_create(&before.definition), old_next));
        back.push(drop_trial.clone());
        let mut create = PlanStep::new(object, preceding(&after_sql, next));
        create.rescue = Some(Rescue {
            steps: 2,
            sql: back,
        });
        steps.push((create, needs));
        steps.push((PlanStep::new(trial_object, drop_trial), Settings::new()));
    }
    steps.push((unlock.session(), Settings::new()));
    steps
}

/// The clauses of `CREATE EVENT`, which stand in this order.
struct Schedule<'a> {
    schedule: &'a str,
    completion: Option<&'a str>,
    status: Option<&'a str>,
    comment: Option<&'a str>,
    body: &'a str,
}

fn clauses(sql: &str) -> Option<Schedule<'_>> {
    let header = parts::header(sql)?;
    let rest = &sql[header.name_range.end..];
    let tokens: Vec<Token> = tokens(rest, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let is = |ix: usize, word: &str| {
        let token = tokens.get(ix);
        token.is_some_and(|token| rest[token.range.clone()].eq_ignore_ascii_case(word))
    };
    let mut depth = 0;
    // Where each clause starts, with its place in the list.
    let mut starts: Vec<(usize, usize)> = Vec::new();
    for (ix, token) in tokens.iter().enumerate() {
        let kind = match () {
            () if is(ix, "(") => {
                depth += 1;
                continue;
            }
            () if is(ix, ")") => {
                depth -= 1;
                continue;
            }
            () if depth > 0 => continue,
            () if is(ix, "on") && is(ix + 1, "schedule") => 0,
            () if is(ix, "on") && is(ix + 1, "completion") => 1,
            () if is(ix, "enable") || is(ix, "disable") => 2,
            () if is(ix, "comment") => 3,
            () if is(ix, "do") => 4,
            () => continue,
        };
        starts.push((kind, token.range.start));
        if kind == 4 {
            break;
        }
    }
    let part = |kind: usize| {
        let at = starts.iter().position(|(known, _)| *known == kind)?;
        let end = starts.get(at + 1).map_or(rest.len(), |(_, start)| *start);
        let end = if kind == 4 { rest.len() } else { end };
        Some(rest[starts[at].1..end].trim_end())
    };
    Some(Schedule {
        schedule: part(0)?,
        completion: part(1),
        status: part(2),
        comment: part(3),
        body: part(4)?,
    })
}

/// `ALTER EVENT` for `CREATE EVENT`. What isn't said would stay as it was, so
/// it says everything.
fn alter_event(sql: &str, was: &ObjectName, name: &ObjectName) -> Option<String> {
    let header = parts::header(sql)?;
    let clauses = clauses(sql)?;
    let definer = header.definer.map(|range| format!("{} ", &sql[range]));
    let mut lines = vec![
        format!(
            "ALTER {}EVENT {}",
            definer.unwrap_or_default(),
            qualified(was)
        ),
        clauses.schedule.to_owned(),
        clauses
            .completion
            .unwrap_or("ON COMPLETION NOT PRESERVE")
            .to_owned(),
    ];
    if was != name {
        lines.push(format!("RENAME TO {}", qualified(name)));
    }
    lines.push(clauses.status.unwrap_or("ENABLE").to_owned());
    lines.push(clauses.comment.unwrap_or("COMMENT ''").to_owned());
    lines.push(clauses.body.to_owned());
    Some(lines.join("\n"))
}

/// The definition of an event with this comment.
fn commented(sql: &str, comment: Option<&str>) -> String {
    let sql = sql.trim_end();
    let Some(clauses) = clauses(sql) else {
        return sql.to_owned();
    };
    let head = &sql[..sql.len() - clauses.body.len()];
    let head = match clauses.comment {
        Some(old) => head.trim_end().strip_suffix(old).unwrap_or(head),
        None => head,
    };
    let comment = comment.map(|text| format!("\nCOMMENT {}", literal(text)));
    let comment = comment.unwrap_or_default();
    format!("{}{comment}\n{}", head.trim_end(), clauses.body)
}

/// The statements that make an event what `sql` says. MariaDB keeps the end of
/// a schedule that doesn't say one, so there it is replaced.
fn event_steps(
    sql: &str,
    was: &ObjectName,
    name: &ObjectName,
    needs: Settings,
    is_maria: bool,
) -> Option<Steps> {
    let object = |name: &ObjectName| ObjectRef::new(ObjectKind::Event, name.clone());
    let alter = alter_event(sql, was, name)?;
    if !is_maria {
        return Some(vec![(PlanStep::new(object(name), alter), needs)]);
    }
    if was == name {
        return Some(vec![(PlanStep::new(object(name), or_replace(sql)), needs)]);
    }
    let old = object(was);
    let drop = PlanStep::new(old.clone(), super::drop(&old));
    Some(vec![
        (PlanStep::new(object(name), plain_create(sql)), needs),
        (drop, Settings::new()),
    ])
}

/// Both with their names.
pub fn replace_event(
    (was, old): (&ObjectName, &Event),
    (name, new): (&ObjectName, &Event),
    options: Options,
    is_maria: bool,
) -> Steps {
    let text = |event: &Event| match options.owners {
        true => event.definition.clone(),
        false => without_definer(&event.definition),
    };
    let uncommented = |event: &Event| {
        let clause = event.comment.as_deref().map(literal);
        let sql = renamed(&text(event), name);
        match clause {
            Some(text) => sql.replacen(&format!("\nCOMMENT {text}"), "", 1),
            None => sql,
        }
    };
    let is_same = (renamed(&text(old), name) == renamed(&text(new), name)
        || uncommented(old) == uncommented(new))
        && old.settings == new.settings;
    // The session's settings would become those of the event, so it takes all
    // of it to change anything.
    if is_same && was == name && (old.comment == new.comment || !options.comments) {
        return Steps::new();
    }
    let mut sql = renamed(&text(new), name);
    // The text can still have the old comment.
    if is_same && options.comments {
        sql = commented(&sql, new.comment.as_deref());
    }
    event_steps(&sql, was, name, settings(&new.settings), is_maria).unwrap_or_default()
}

pub fn text_header(sql: &str) -> Option<TextHeader> {
    let header = parts::header(sql)?;
    let object = match header.table {
        Some((mut table, _)) => {
            if table.schema.is_empty() {
                table.schema.clone_from(&header.name.schema);
            }
            ObjectRef::new(ObjectKind::Trigger, table).with_detail(header.name.name)
        }
        None => ObjectRef::new(header.kind, header.name),
    };
    let object = match (object.kind, parts::routine_header(sql)) {
        (ObjectKind::Routine(_), Some(routine)) => {
            let types = routine.arguments.iter().map(|a| a.type_name.as_str());
            let types: Vec<_> = types.collect();
            object.with_detail(types.join(", "))
        }
        _ => object,
    };
    Some(TextHeader {
        object,
        replace_at: header.after_create,
        or_replace: header.or_replace,
    })
}

/// Where the code of a routine, trigger, or event is, and what only means
/// something within it.
pub fn code(sql: &str) -> Option<Code> {
    let header = parts::header(sql)?;
    let all: Vec<Token> = tokens(sql, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| all.get(ix).map_or("", |token| &sql[token.range.clone()]);
    let is = |ix: usize, word: &str| text(ix).eq_ignore_ascii_case(word);
    let mut code = Code::default();
    // One after another, with commas between them.
    let declare = |code: &mut Code, mut ix: usize| {
        loop {
            let Some(token) = all.get(ix) else { return };
            code.variables.push(super::bare(text(ix)).to_lowercase());
            code.own.push(token.range.clone());
            if text(ix + 1) != "," {
                return;
            }
            ix += 2;
        }
    };
    let start = match header.kind {
        ObjectKind::Trigger => {
            let rows = super::project::row_columns(sql).into_iter();
            code.own.extend(rows.map(|(range, _)| range));
            header.order.map_or(header.rest_at, |order| order.end)
        }
        ObjectKind::Event => sql.trim_end().len() - clauses(sql.trim_end())?.body.len(),
        ObjectKind::Routine(_) => {
            let first = all
                .iter()
                .position(|token| token.range.start >= header.name_range.end)?;
            let mut depth = 0usize;
            for ix in first..all.len() {
                let starts = match text(ix) {
                    "(" => {
                        depth += 1;
                        depth == 1
                    }
                    ")" => {
                        depth = depth.saturating_sub(1);
                        false
                    }
                    "," => depth == 1,
                    _ => false,
                };
                if starts && text(ix + 1) != ")" {
                    let has_mode = ["in", "out", "inout"].iter().any(|word| is(ix + 1, word));
                    let at = ix + 1 + usize::from(has_mode);
                    code.variables.push(super::bare(text(at)).to_lowercase());
                    code.own
                        .extend(all.get(at).map(|token| token.range.clone()));
                }
                if depth == 0 {
                    break;
                }
            }
            header.name_range.end
        }
        _ => return None,
    };
    for (ix, token) in all.iter().enumerate() {
        if token.range.start >= start && is(ix, "declare") {
            declare(&mut code, ix + 1);
        }
    }
    code.body = start..sql.len();
    Some(code)
}

/// The text with its schema and the definer it had, if it says neither.
fn completed(sql: &str, schema: &str, owner: Option<&str>) -> String {
    let Some(header) = parts::header(sql) else {
        return sql.to_owned();
    };
    let mut sql = sql.to_owned();
    // From the end, so that the places stay right.
    if let Some((table, range)) = header.table
        && table.schema.is_empty()
    {
        sql.replace_range(range, &qualified(&ObjectName::new(schema, table.name)));
    }
    if header.name.schema.is_empty() {
        let name = ObjectName::new(schema, header.name.name);
        sql.replace_range(header.name_range, &qualified(&name));
    }
    if let (None, Some(owner)) = (header.definer, owner) {
        sql.insert_str(header.definer_at, owner);
    }
    sql
}

/// A view that names a table without its schema means the one it is in itself.
/// The server would look in whichever database the session uses.
fn use_schema(object: &ObjectRef, sql: &str) -> Steps {
    if !matches!(object.kind, ObjectKind::Relation(_)) {
        return Steps::new();
    }
    let analysis = analyze(sql, 0..sql.len(), &MySqlDialect);
    let mut names = analysis.references.iter();
    if !names.any(|name| name.kind == ReferenceKind::Table && name.path.len() == 1) {
        return Steps::new();
    }
    let sql = format!("USE {}", quoted(&object.name.schema));
    let step = PlanStep::new(object.clone(), sql).session();
    vec![(step, Settings::new())]
}

/// How to save what somebody has written.
pub fn save_text(change: &TextChange<'_>, is_maria: bool) -> Result<Plan, String> {
    let object = change.object;
    let schema = &object.name.schema;
    let Some((catalog, old)) = change.old else {
        let sql = completed(change.sql, schema, None);
        let mut steps = use_schema(object, &sql);
        steps.push((PlanStep::new(object.clone(), sql), Settings::new()));
        return Ok(alter::finish(steps));
    };
    let gone = || "It isn't there any longer.".to_owned();
    let place = catalog.schema(&old.name.schema).ok_or_else(gone)?;
    let options = Options::default();
    let name = &object.name;
    match old.kind {
        ObjectKind::Relation(_) => {
            let view = place.relation(&old.name.name).ok_or_else(gone)?;
            let sql = or_replace(&completed(change.sql, schema, Some(&definer(&view.owner))));
            let mut plan = Plan::default();
            if *name != old.name && name.schema == old.name.schema {
                let renames = Renames {
                    objects: vec![(old.clone(), name.clone())],
                    ..Renames::default()
                };
                let to = super::project::Names::new(&renames, is_maria)
                    .project(catalog, super::project::Reach::All);
                let changed = Changed {
                    from: catalog.clone(),
                    to,
                    renames,
                };
                plan = alter::alter(changed.change(change.options), is_maria);
            }
            let collation = view.options.iter();
            let collation: Vec<String> = collation
                .filter(|option| option.starts_with("collation_connection="))
                .cloned()
                .collect();
            let mut steps = use_schema(object, &sql);
            steps.push((PlanStep::new(object.clone(), sql), settings(&collation)));
            if name.schema != old.name.schema {
                let step = PlanStep::new(old.clone(), super::drop(old));
                steps.push((step, Settings::new()));
            }
            let own = alter::finish(steps);
            plan.steps.extend(own.steps);
            let all = plan.steps.iter().map(|step| step.step.sql.as_str());
            plan.delimiter = super::free_delimiter(all);
            Ok(plan)
        }
        ObjectKind::Routine(kind) => {
            let mut routines = place.routines.iter();
            let found = routines.find(|r| r.name == old.name.name && r.kind == kind);
            let before = found.ok_or_else(gone)?;
            let sql = completed(change.sql, schema, Some(&definer(&before.owner)));
            let new_kind = match object.kind {
                ObjectKind::Routine(kind) => kind,
                _ => kind,
            };
            let new = Routine {
                name: name.name.clone(),
                kind: new_kind,
                definition: Some(sql.clone()),
                signature: object.detail.clone().unwrap_or_default(),
                ..before.clone()
            };
            if new_kind != kind {
                // A function and a procedure can share a name.
                let steps = vec![
                    (
                        PlanStep::new(object.clone(), plain_create(&sql)),
                        settings(&before.settings),
                    ),
                    (
                        PlanStep::new(old.clone(), super::drop(old)),
                        Settings::new(),
                    ),
                ];
                return Ok(alter::finish(steps));
            }
            let steps = replace_routine(&Replace {
                was: &old.name,
                old: before,
                named: before,
                name,
                new: &new,
                options,
                is_maria,
                is_taken: &|other| {
                    let schema = catalog.schema(&other.schema);
                    schema.is_some_and(|schema| {
                        let mut routines = schema.routines.iter();
                        routines.any(|r| r.name == other.name && r.kind == kind)
                    })
                },
            });
            let mut all = steps.trial;
            all.extend(steps.steps);
            Ok(alter::finish(all))
        }
        ObjectKind::Trigger => {
            let table = place.relation(&old.name.name).ok_or_else(gone)?;
            let detail = old.detail.as_deref().unwrap_or_default();
            let at = table.triggers.iter().position(|t| t.name == detail);
            let at = at.ok_or_else(gone)?;
            let before = &table.triggers[at];
            let owner = parts::header(&before.definition)
                .and_then(|header| header.definer)
                .map(|range| format!("{} ", &before.definition[range]));
            let sql = completed(change.sql, schema, owner.as_deref());
            let after = Trigger {
                name: object.detail.clone().unwrap_or_default(),
                definition: sql,
                ..before.clone()
            };
            let next = |trigger: &Trigger| {
                let own = moment(&trigger.definition);
                let mut behind = table.triggers[at + 1..].iter();
                let next = behind.find(|other| moment(&other.definition) == own);
                next.map(|next| next.name.as_str())
            };
            // At another moment or table, it comes after all others.
            let same_place =
                *name == old.name && moment(&after.definition) == moment(&before.definition);
            let new_next = match same_place {
                true => next(before),
                false => None,
            };
            let steps = replace_trigger(
                (&old.name, before, next(before)),
                (name, &after, new_next),
                is_maria,
            );
            Ok(alter::finish(steps))
        }
        ObjectKind::Event => {
            let before = place.event(&old.name.name).ok_or_else(gone)?;
            let sql = completed(change.sql, schema, Some(&definer(&before.owner)));
            let missing = "An event needs a schedule and something to do.";
            let needs = settings(&before.settings);
            let steps = event_steps(&sql, &old.name, name, needs, is_maria).ok_or(missing)?;
            Ok(alter::finish(steps))
        }
        _ => Err("This can't be saved as text.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_for_a_moment() {
        let long = "x".repeat(64);
        let name = free_name(&ObjectName::new("s", long.as_str()), |_| false);
        assert_eq!(name.name.chars().count(), 64);
        let taken = |name: &ObjectName| name.name == "otterbase p";
        let name = free_name(&ObjectName::new("s", "p"), taken);
        assert_eq!(name.name, "otterbase 2 p");
    }

    #[test]
    fn the_first_words_change() {
        let sql = "create or  replace definer=`a`@`%` procedure if not exists s.p() begin end";
        assert_eq!(
            plain_create(sql),
            "create definer=`a`@`%` procedure s.p() begin end"
        );
        assert_eq!(
            or_replace("create view v as select 1"),
            "create OR REPLACE view v as select 1"
        );
        let trigger = "create trigger t before insert on x for each row set new.a = 1";
        assert_eq!(moment(trigger), "before insert");
        assert_eq!(
            completed(trigger, "s", Some("DEFINER=`a`@`%` ")),
            "create DEFINER=`a`@`%` trigger `s`.`t` before insert on `s`.`x` for each row \
             set new.a = 1"
        );
        let placed = preceding(trigger, Some("o"));
        assert_eq!(
            placed,
            "create trigger t before insert on x for each row PRECEDES `o` set new.a = 1"
        );
        assert_eq!(preceding(&placed, Some("other")), placed);
    }

    #[test]
    fn finds_the_code() {
        let sql = "CREATE DEFINER=`a`@`%` PROCEDURE `s`.`p`(IN total int, OUT `b c` decimal(5, 2))\n\
                   COMMENT 'x' begin declare i, J int default 0; select total from t; end";
        let found = code(sql).unwrap();
        assert_eq!(found.variables, ["total", "b c", "i", "j"]);
        assert!(sql[found.body].starts_with("(IN total"));
        let sql = "create event e on schedule every 1 day comment 'do' do delete from t";
        assert_eq!(&sql[code(sql).unwrap().body], "do delete from t");
        let sql = "create trigger t before insert on x for each row precedes `o` set new.a = 1";
        let found = code(sql).unwrap();
        assert_eq!(&sql[found.body], " set new.a = 1");
        assert_eq!(&sql[found.own[0].clone()], "a");
        assert_eq!(code("create view v as select 1"), None);
    }

    #[test]
    fn events_say_everything() {
        let name = ObjectName::new("s", "e");
        let sql = "create event s.e on schedule every (1 + 1) day do begin comment(); end";
        assert_eq!(
            alter_event(sql, &name, &name).unwrap(),
            "ALTER EVENT `s`.`e`\non schedule every (1 + 1) day\nON COMPLETION NOT PRESERVE\n\
             ENABLE\nCOMMENT ''\ndo begin comment(); end"
        );
        let sql = "CREATE DEFINER=`a`@`%` EVENT `s`.`e`\nON SCHEDULE EVERY 1 DAY\n\
                   ON COMPLETION PRESERVE\nDISABLE\nCOMMENT 'do it'\nDO select 1";
        let new = ObjectName::new("s", "f");
        assert_eq!(
            alter_event(sql, &name, &new).unwrap(),
            "ALTER DEFINER=`a`@`%` EVENT `s`.`e`\nON SCHEDULE EVERY 1 DAY\n\
             ON COMPLETION PRESERVE\nRENAME TO `s`.`f`\nDISABLE\nCOMMENT 'do it'\nDO select 1"
        );
        assert_eq!(commented(sql, Some("x")), sql.replace("do it", "x"));
        let bare = commented(sql, None);
        assert_eq!(bare, sql.replace("\nCOMMENT 'do it'", ""));
        assert_eq!(commented(&bare, Some("do it")), sql);
        assert!(alter_event("create event e do select 1", &name, &name).is_none());
    }
}
