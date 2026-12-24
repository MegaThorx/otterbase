//! Finds what has to change along with the name of an object: the text of
//! functions, which the database doesn't look into, and that of open scripts.
//!
//! On PostgreSQL, views, keys, and the like follow by themselves. On MySQL and
//! MariaDB, only keys do, and nothing can be taken back, so a [`Plan`] changes
//! views, routines, triggers, and events one after another. What builds SQL
//! while it runs, or lives outside of the database, can't be seen from here.

use std::{collections::HashSet, ops::Range, sync::Arc};

use crate::{
    Connection, QueryError,
    catalog::{
        Catalog, Evidence, Introspect, ObjectKind, ObjectName, ObjectRef, RoutineKind, Schema,
        Schemas,
    },
    ddl::{Baseline, ChangeOptions, Changed, Code, DdlWriter, Plan},
    dialect::{Dialect, Statement, TokenKind, mentions, tokens},
    runtime::Pending,
    sql::navigate::{Script, Symbol, apply},
};

/// Where the name of the object stands in a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub range: Range<usize>,
    /// Counted from 1.
    pub line: usize,
    /// The whole line, without the space around it.
    pub text: String,
    /// The name in this line.
    pub mark: Range<usize>,
    /// Whether it means the object for sure. The others can be a variable, a
    /// column of another table, or part of a string.
    pub is_certain: bool,
}

/// A routine, trigger, or event whose text has the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeText {
    pub object: ObjectRef,
    /// The statement that creates it again.
    pub definition: String,
    /// In the body.
    pub places: Vec<Place>,
    /// Around the body, where the name has to change with the first of them.
    header: Vec<Range<usize>>,
}

impl CodeText {
    /// The statement with the new name at the chosen places. `None` if there
    /// are none.
    pub fn changed(&self, chosen: &[bool], new: &str) -> Option<String> {
        let chosen = self.places.iter().zip(chosen).filter(|(_, on)| **on);
        let mut ranges: Vec<_> = chosen.map(|(place, _)| place.range.clone()).collect();
        if ranges.is_empty() {
            return None;
        }
        ranges.extend(self.header.iter().cloned());
        ranges.sort_by_key(|range| range.start);
        let edits: Vec<_> = ranges
            .into_iter()
            .map(|range| (range, new.to_owned()))
            .collect();
        Some(apply(&self.definition, &edits))
    }
}

/// All that names an object in the database.
#[derive(Debug, Clone, Default)]
pub struct Naming {
    pub texts: Vec<CodeText>,
    /// Views and routines whose text this user can't read.
    pub unread: Vec<ObjectName>,
    /// Set if a plan has to change them. It is what the plan is made for.
    pub baseline: Option<Baseline>,
    /// What else the server has around it.
    around: Arc<Catalog>,
    /// Whether tables are told apart by upper and lower case.
    exact_tables: bool,
}

impl Naming {
    /// Everything that gives the object its new name, with the chosen places
    /// of each text, or why that can't be.
    pub fn plan(
        &self,
        dialect: &dyn Dialect,
        ddl: &dyn DdlWriter,
        object: &ObjectRef,
        new: &str,
        chosen: &[Vec<bool>],
        options: &ChangeOptions,
    ) -> Result<Plan, String> {
        let gone = || "It isn't there any longer.".to_owned();
        let from = &self.baseline.as_ref().ok_or_else(gone)?.catalog;
        let name = ObjectName::new(object.name.schema.clone(), new);
        // The plan would take the other one away.
        let mut known = [from, &self.around].into_iter();
        if known.any(|known| Changed::is_taken(ddl, known, object, &name, self.exact_tables)) {
            let shown = match object.kind.is_part() {
                true => new.to_owned(),
                false => name.to_string(),
            };
            return Err(format!("“{shown}” is there already."));
        }
        let mut to = (**from).clone();
        let quoted = dialect.identifier(new);
        for (text, chosen) in self.texts.iter().zip(chosen) {
            if let Some(sql) = text.changed(chosen, &quoted) {
                put(&mut to, &text.object, sql);
            }
        }
        // This also changes the views, and what is about the object itself.
        let named = Changed::rename(ddl, &to, object, &name).ok_or_else(gone)?;
        let changed = Changed {
            from: (**from).clone(),
            ..named
        };
        changed.plan(ddl, options).ok_or_else(gone)
    }
}

/// Gives a routine, trigger, or event another definition.
fn put(catalog: &mut Catalog, object: &ObjectRef, sql: String) {
    let mut schemas = catalog.schemas.iter_mut();
    let Some(schema) = schemas.find(|schema| schema.name == object.name.schema) else {
        return;
    };
    let schema = Arc::make_mut(schema);
    let (name, detail) = (&object.name.name, object.detail.as_deref());
    match object.kind {
        ObjectKind::Routine(kind) => {
            let mut all = schema.routines.iter_mut();
            if let Some(found) = all.find(|one| one.kind == kind && one.name == *name) {
                found.definition = Some(sql);
            }
        }
        ObjectKind::Trigger => {
            let mut all = schema.relations.iter_mut();
            let table = all.find(|one| one.name == *name);
            let mut triggers = table.into_iter().flat_map(|table| &mut table.triggers);
            if let Some(found) = triggers.find(|one| Some(&*one.name) == detail) {
                found.definition = sql;
            }
        }
        ObjectKind::Event => {
            let mut all = schema.events.iter_mut();
            if let Some(found) = all.find(|one| one.name == *name) {
                found.definition = sql;
            }
        }
        _ => {}
    }
}

/// Every routine, trigger, and event of a schema, with its definition.
fn code_of(schema: &Schema) -> Vec<(ObjectRef, &str)> {
    let named = |name: &str| ObjectName::new(schema.name.clone(), name);
    let mut all = Vec::new();
    for routine in &schema.routines {
        let object = ObjectRef::new(ObjectKind::Routine(routine.kind), named(&routine.name));
        let object = object.with_detail(&routine.signature);
        all.extend(routine.definition.as_deref().map(|sql| (object, sql)));
    }
    for table in &schema.relations {
        for trigger in &table.triggers {
            let object = ObjectRef::new(ObjectKind::Trigger, named(&table.name));
            all.push((object.with_detail(&trigger.name), &trigger.definition));
        }
    }
    for event in &schema.events {
        let object = ObjectRef::new(ObjectKind::Event, named(&event.name));
        all.push((object, &event.definition));
    }
    all
}

/// The line around a place, without the space around it, and the place in it.
fn line_of(text: &str, range: &Range<usize>) -> (String, Range<usize>) {
    let start = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
    let end = text[range.end..].find('\n');
    let end = end.map_or(text.len(), |at| at + range.end);
    let line = &text[start..end];
    let start = start + line.len() - line.trim_start().len();
    (
        line.trim().to_owned(),
        range.start - start..range.end - start,
    )
}

/// Where an open script names the object. `exact` says whether tables with
/// another case are others, for databases that leave this to the server.
pub fn places(script: &Script, object: &ObjectRef, exact: bool) -> Vec<Place> {
    let schema = schema_of(object);
    let name = object.short_name();
    let mut found = mentions(script.sql, script.dialect.lex_rules(), name, schema);
    let is_mysql = script.dialect.lex_rules().mysql;
    let is_table = matches!(object.kind, ObjectKind::Relation(_) | ObjectKind::Sequence);
    if is_mysql && exact && is_table {
        found.retain(|one| script.sql[one.range.clone()].trim_matches(['`', '"']) == name);
    }
    if found.is_empty() {
        return Vec::new();
    }
    let names = script.names_like(name);
    // One of these could have something with the same name.
    let before = script.search_path.iter();
    let mut before = before.take_while(|name| **name != object.name.schema);
    let knows_path = before.all(|name| {
        let schema = script.catalog.schema(name);
        schema.is_some_and(|schema| schema.loaded)
    });
    let alone: Vec<_> = tokens(script.sql, script.dialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| token.range)
        .collect();
    // Names without a schema only have one place there.
    let is_elsewhere = is_mysql
        && !object.kind.is_part()
        && !script.search_path.is_empty()
        && !script.search_path.contains(&object.name.schema);
    let found = found.into_iter().filter_map(|mention| {
        if is_mysql && is_other_kind(script.sql, object, &alone, &mention.range) {
            return None;
        }
        let meaning = names.iter().find(|one| one.range == mention.range);
        let is_known = meaning.is_some_and(|one| is_it(&one.symbol, object));
        let is_certain = match meaning.map(|one| &one.symbol) {
            Some(_) if is_known => true,
            // Something else with the same name.
            Some(Symbol::Local(_) | Symbol::Object(_) | Symbol::Parameter(_)) => return None,
            Some(Symbol::Unknown(..)) | None => is_plain(script, object, &alone, &mention.range),
        };
        let has_schema =
            !object.kind.is_part() && script.sql[..mention.range.start].trim_end().ends_with('.');
        let is_owner = script.sql[mention.range.end..]
            .trim_start()
            .starts_with('.');
        if is_elsewhere && !has_schema && !is_known && !is_owner {
            return None;
        }
        let (text, mark) = line_of(script.sql, &mention.range);
        let place = Place {
            range: mention.range,
            line: mention.line,
            text,
            mark,
            is_certain: is_certain && (knows_path || has_schema),
        };
        Some((place, is_known, has_schema))
    });
    let mut found: Vec<_> = found.collect();
    // In `select orders.id from shop.orders`, the first one is as clear as the
    // second, unless the query also has `orders` without a schema.
    let is_owner = |place: &Place| script.sql[place.range.end..].trim_start().starts_with('.');
    let sources: Vec<_> = found
        .iter()
        .filter(|(place, is_known, _)| *is_known && !is_owner(place))
        .map(|(place, _, has_schema)| (place.range.start, *has_schema))
        .collect();
    for (place, is_known, _) in &mut found {
        if !*is_known || place.is_certain || object.kind.is_part() || !is_owner(place) {
            continue;
        }
        let mut statements = script.statements.iter();
        let own = statements.find(|one| one.range.contains(&place.range.start));
        let mut near = sources
            .iter()
            .filter(|(at, _)| own.is_some_and(|own| own.range.contains(at)))
            .peekable();
        place.is_certain = near.peek().is_some() && near.all(|(_, has_schema)| *has_schema);
    }
    found.into_iter().map(|(place, ..)| place).collect()
}

/// MySQL has functions and procedures of the same name, and only `call` runs a
/// procedure.
fn is_other_kind(
    sql: &str,
    object: &ObjectRef,
    alone: &[Range<usize>],
    range: &Range<usize>,
) -> bool {
    let ObjectKind::Routine(kind) = object.kind else {
        return false;
    };
    let Ok(at) = alone.binary_search_by_key(&range.start, |one| one.start) else {
        return false;
    };
    let text = |at: usize| alone.get(at).map(|range| &sql[range.clone()]);
    let first = match at >= 2 && text(at - 1) == Some(".") {
        true => at - 2,
        false => at,
    };
    let word = first.checked_sub(1).and_then(text).unwrap_or_default();
    let word = word.to_ascii_lowercase();
    let is_procedure = kind == RoutineKind::Procedure;
    match word.as_str() {
        "call" | "procedure" => !is_procedure,
        "function" => is_procedure,
        _ => is_procedure && text(at + 1) == Some("("),
    }
}

/// Whether a name outside of a query, as in `return shop.f(1)`, can only be
/// the object: a function that is called, or anything with its schema.
fn is_plain(
    script: &Script,
    object: &ObjectRef,
    alone: &[Range<usize>],
    range: &Range<usize>,
) -> bool {
    // Inside of a string it isn't one of them.
    let Ok(at) = alone.binary_search_by_key(&range.start, |one| one.start) else {
        return false;
    };
    if object.kind.is_part() || alone[at] != *range {
        return false;
    }
    let text = |at: usize| alone.get(at).map(|range| &script.sql[range.clone()]);
    let has_schema = at >= 2 && text(at - 1) == Some(".");
    if script.dialect.lex_rules().mysql {
        let first = if has_schema { at - 2 } else { at };
        let word = first.checked_sub(1).and_then(text).unwrap_or_default();
        let word = word.to_ascii_lowercase();
        let is_first = script.search_path.first() == Some(&object.name.schema);
        // `call p`, and statements that aren't queries, such as `truncate t`
        let is_named = match object.kind {
            ObjectKind::Routine(_) => ["call", "procedure", "function"].contains(&&*word),
            _ => ["table", "truncate"].contains(&&*word),
        };
        if is_named && (has_schema || is_first) {
            return true;
        }
    }
    let is_member = at >= 1 && text(at - 1) == Some(".");
    let is_call = text(at + 1) == Some("(");
    let is_routine = matches!(object.kind, ObjectKind::Routine(_));
    let is_found = !is_member && script.search_path.contains(&object.name.schema);
    // `mentions` has left out those of other schemas.
    is_call == is_routine && (has_schema || (is_routine && is_found))
}

fn schema_of(object: &ObjectRef) -> Option<&str> {
    // The schema of a column says nothing about how the column is written.
    (!object.kind.is_part()).then_some(object.name.schema.as_str())
}

/// Calls don't tell which of several functions they mean.
fn is_it(symbol: &Symbol, object: &ObjectRef) -> bool {
    let Symbol::Object(found) = symbol else {
        return false;
    };
    let same_kind = match (found.kind, object.kind) {
        (ObjectKind::Relation(_), ObjectKind::Relation(_)) => true,
        (ObjectKind::Routine(_), ObjectKind::Routine(_)) => true,
        (found, object) => found == object,
    };
    let same_part = !object.kind.is_part() || found.detail == object.detail;
    same_kind && same_part && found.name == object.name
}

/// The same for a server that keeps the text of all code as it was written.
/// `path` is the schema that its names are in.
fn code_text(
    owner: ObjectRef,
    definition: &str,
    code: &Code,
    object: &ObjectRef,
    dialect: &dyn Dialect,
    catalog: &Catalog,
    exact: bool,
) -> Option<CodeText> {
    let at = code.body.start;
    let sql = &definition[code.body.clone()];
    let path = [owner.name.schema.clone()];
    let script = Script {
        sql,
        statements: &statements(sql, dialect),
        dialect,
        catalog,
        search_path: &path,
    };
    let mut places = places(&script, object, exact);
    let name = object.short_name().to_lowercase();
    let is_variable = object.kind.is_part() && code.variables.contains(&name);
    let lines_before = definition[..at].matches('\n').count();
    for place in &mut places {
        // A variable comes before a column.
        let has_owner = sql[..place.range.start].trim_end().ends_with('.');
        place.is_certain &= !is_variable || has_owner;
        place.range = place.range.start + at..place.range.end + at;
        place.line += lines_before;
        (place.text, place.mark) = line_of(definition, &place.range);
    }
    places.retain(|place| !code.own.contains(&place.range));
    (!places.is_empty()).then(|| CodeText {
        object: owner,
        definition: definition.to_owned(),
        places,
        header: Vec::new(),
    })
}

/// Reads the definition of a function: where its body is, and which places
/// have the name.
fn routine_text(
    routine: ObjectRef,
    definition: String,
    object: &ObjectRef,
    dialect: &dyn Dialect,
    catalog: &Catalog,
    path: &[String],
) -> Option<CodeText> {
    let rules = dialect.lex_rules();
    // The body is the last string that is quoted with dollars.
    let body = tokens(&definition, rules)
        .filter(|token| token.kind == TokenKind::String)
        .map(|token| token.range)
        .filter(|range| definition[range.clone()].starts_with('$'))
        .last()?;
    let tag = definition[body.start + 1..].find('$')? + 2;
    let body = body.start + tag..body.end.checked_sub(tag)?;
    let sql = readable(definition.get(body.clone())?, dialect);
    // With a path of its own, only names with a schema are clear.
    let sets_path = tokens(&definition[..body.start], rules)
        .filter(|token| token.kind == TokenKind::Word)
        .any(|token| definition[token.range].eq_ignore_ascii_case("search_path"));
    let path = if sets_path { &[] } else { path };
    let statements = statements(&sql, dialect);
    let script = Script {
        sql: &sql,
        statements: &statements,
        dialect,
        catalog,
        search_path: path,
    };
    let mut places = places(&script, object, true);
    let several = matches!(object.kind, ObjectKind::Routine(_)) && {
        let schema = catalog.schema(&object.name.schema);
        let routines = schema.iter().flat_map(|schema| &schema.routines);
        routines.filter(|one| one.name == object.name.name).count() > 1
    };
    let lines_before = definition[..body.start].matches('\n').count();
    for place in &mut places {
        place.range = place.range.start + body.start..place.range.end + body.start;
        place.line += lines_before;
        place.is_certain &= !several;
        (place.text, place.mark) = line_of(&definition, &place.range);
    }
    if places.is_empty() {
        return None;
    }
    Some(CodeText {
        header: header(&definition[..body.start], &routine, object, dialect),
        places,
        object: routine,
        definition,
    })
}

/// The name in front of the body. The server always writes it with its schema
/// there, unlike the names of arguments.
fn header(
    text: &str,
    routine: &ObjectRef,
    object: &ObjectRef,
    dialect: &dyn Dialect,
) -> Vec<Range<usize>> {
    if object.kind.is_part() {
        return Vec::new();
    }
    let is_itself = is_same_routine(routine, object);
    let found = mentions(
        text,
        dialect.lex_rules(),
        &object.name.name,
        schema_of(object),
    );
    let mut found = found
        .into_iter()
        .map(|mention| mention.range)
        .filter(|range| text[..range.start].ends_with('.'));
    // Its own name comes first.
    let own = if routine.name == object.name {
        found.next()
    } else {
        None
    };
    let others = found.filter(|range| match object.kind {
        ObjectKind::Routine(_) => text[range.end..].starts_with('('),
        _ => true,
    });
    let others: Vec<_> = others.collect();
    own.filter(|_| is_itself)
        .into_iter()
        .chain(others)
        .collect()
}

fn is_same_routine(one: &ObjectRef, other: &ObjectRef) -> bool {
    matches!(other.kind, ObjectKind::Routine(_))
        && one.name == other.name
        && one.detail == other.detail
}

/// `perform f()` is `select f()` without a result, and both have the same
/// length with a space.
fn readable(body: &str, dialect: &dyn Dialect) -> String {
    let edits: Vec<_> = tokens(body, dialect.lex_rules())
        .filter(|token| token.kind == TokenKind::Word)
        .filter(|token| body[token.range.clone()].eq_ignore_ascii_case("perform"))
        .map(|token| (token.range, "select ".to_owned()))
        .collect();
    apply(body, &edits)
}

/// The queries in the body of a function, without the words of the procedural
/// language around them.
fn statements(body: &str, dialect: &dyn Dialect) -> Vec<Statement> {
    let mut first: HashSet<&str> = ["select", "insert", "update", "delete", "merge", "with"].into();
    let mut ends: HashSet<&str> = ["then", "loop"].into();
    let is_mysql = dialect.lex_rules().mysql;
    if is_mysql {
        first.insert("replace");
        ends.insert("do");
    }
    let mut found = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth = 0usize;
    // `case when … then` inside of a query isn't its end.
    let mut cases = 0usize;
    let mut last = 0;
    let mut add = |start: &mut Option<usize>, end: usize| {
        if let Some(start) = start.take() {
            found.push(Statement {
                range: start..end,
                body: start..end,
                end,
            });
        }
    };
    for token in tokens(body, dialect.lex_rules()) {
        let text = body[token.range.clone()].to_ascii_lowercase();
        // `insert(…)` and `replace(…)` are functions there.
        let is_call = is_mysql
            && ["insert", "replace"].contains(&&*text)
            && body[token.range.end..].trim_start().starts_with('(');
        match (token.kind, text.as_str()) {
            (TokenKind::Semicolon, _) => {
                add(&mut start, last);
                (depth, cases) = (0, 0);
            }
            (TokenKind::Symbol, "(") => depth += 1,
            (TokenKind::Symbol, ")") => {
                depth = depth.saturating_sub(1);
            }
            (TokenKind::Word, "case") if start.is_some() => cases += 1,
            (TokenKind::Word, "end") if start.is_some() => cases = cases.saturating_sub(1),
            (TokenKind::Word, word) if ends.contains(word) && depth == 0 && cases == 0 => {
                add(&mut start, last);
            }
            (TokenKind::Word, word) if first.contains(word) && start.is_none() && !is_call => {
                start = Some(token.range.start);
                (depth, cases) = (0, 0);
            }
            _ => {}
        }
        last = token.range.end;
    }
    add(&mut start, last);
    found
}

impl Connection {
    /// Whatever has to change with the name of an object. `path` is where
    /// names without a schema are looked for.
    pub fn naming(
        &self,
        object: &ObjectRef,
        path: Vec<String>,
    ) -> Pending<Result<Naming, QueryError>> {
        let (this, object) = (self.clone(), object.clone());
        self.spawn(async move {
            let ddl = this.dialect().ddl_for(this.server());
            if let Some((ddl, unread)) = ddl.and_then(|ddl| Some((ddl, ddl.unread_code()?))) {
                return this.naming_by_plan(ddl, unread, &object).await;
            }
            let usages = this.usages(&object).recv().await;
            let gone = || QueryError::new("The connection was closed.");
            let usages = usages.map_err(|_| gone())??;
            let named = usages.into_iter();
            let mut routines: Vec<ObjectRef> = named
                .filter(|usage| matches!(usage.evidence, Evidence::Text { .. }))
                .map(|usage| usage.object)
                .collect();
            if matches!(object.kind, ObjectKind::Routine(_)) {
                // It can call itself.
                routines.push(object.clone());
            }
            routines.dedup();
            // Whatever comes first on the path hides the rest.
            let mut schemas = path.clone();
            if !schemas.contains(&object.name.schema) {
                schemas.push(object.name.schema.clone());
            }
            let what = Introspect {
                schemas: Schemas::Named(schemas),
                ..Introspect::default()
            };
            let catalog = this.introspect(what).recv().await;
            let catalog = catalog.map_err(|_| gone())??;
            let mut found = Vec::new();
            for routine in routines {
                let read = this.introspect(Introspect::object(&routine)).recv().await;
                let read = read.map_err(|_| gone())??;
                let signature = routine.detail.as_deref().unwrap_or_default();
                let definition = read
                    .schema(&routine.name.schema)
                    .and_then(|schema| schema.routine(routine.kind, &routine.name.name, signature))
                    .and_then(|routine| routine.definition.clone());
                let Some(definition) = definition else {
                    continue;
                };
                let dialect = this.dialect();
                found.extend(routine_text(
                    routine, definition, &object, dialect, &catalog, &path,
                ));
            }
            Ok(Naming {
                texts: found,
                ..Naming::default()
            })
        })
    }

    async fn naming_by_plan(
        &self,
        ddl: &'static dyn DdlWriter,
        unread: &str,
        object: &ObjectRef,
    ) -> Result<Naming, QueryError> {
        let gone = || QueryError::new("The connection was closed.");
        let what = Introspect {
            mentions: true,
            ..Introspect::with_dependents(object)
        };
        let read = self.introspect(what.clone()).recv().await;
        let read = read.map_err(|_| gone())??;
        // What the other names in these texts mean.
        let used = read.schemas.iter();
        let used = used.filter(|schema| !code_of(schema).is_empty());
        let mut schemas: Vec<_> = used.map(|schema| schema.name.clone()).collect();
        if !schemas.contains(&object.name.schema) {
            schemas.push(object.name.schema.clone());
        }
        let around = Introspect {
            schemas: Schemas::Named(schemas),
            ..Introspect::default()
        };
        let catalog = self.introspect(around).recv().await;
        let catalog = catalog.map_err(|_| gone())??;
        let exact = self.server().exact_table_names;
        let mut texts = Vec::new();
        for schema in &read.schemas {
            for (owner, definition) in code_of(schema) {
                if let Some(code) = ddl.code(definition) {
                    let dialect = self.dialect();
                    texts.extend(code_text(
                        owner, definition, &code, object, dialect, &catalog, exact,
                    ));
                }
            }
        }
        let unread = self.metadata().fetch(unread).await?;
        let unread = unread
            .iter()
            .map(|row| ObjectName::new(row.text(0), row.text(1)));
        Ok(Naming {
            texts,
            unread: unread.collect(),
            baseline: Some(Baseline {
                what,
                catalog: Arc::new(read),
            }),
            around: Arc::new(catalog),
            exact_tables: exact,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalog::ObjectName, driver};

    #[test]
    fn finds_queries_in_procedural_code() {
        let dialect = driver::by_id("postgres").unwrap().dialect();
        let body = "declare n int; begin if exists (select 1 from a) then update b set c = \
                    case when d then 1 else 2 end where e; end if; for r in select f from g loop \
                    perform h(r.f); end loop; return query with x as (select 1) table x; end";
        let sql = readable(body, dialect);
        assert_eq!(sql.len(), body.len());
        let found = statements(&sql, dialect).into_iter();
        let found: Vec<_> = found.map(|one| sql[one.body].to_owned()).collect();
        assert_eq!(
            found,
            [
                "select 1 from a)",
                "update b set c = case when d then 1 else 2 end where e",
                "select f from g",
                "select  h(r.f)",
                "with x as (select 1) table x",
            ]
        );
    }

    #[test]
    fn a_schema_in_the_query_makes_its_other_names_clear() {
        let dialect = driver::by_id("postgres").unwrap().dialect();
        let shop = crate::catalog::Schema {
            name: "shop".into(),
            loaded: true,
            relations: vec![crate::catalog::Relation {
                name: "orders".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        // What `public` has isn't known.
        let catalog = Catalog {
            schemas: vec![std::sync::Arc::new(shop)],
            ..Default::default()
        };
        let certain = |sql: &str| -> Vec<bool> {
            let script = Script {
                sql,
                statements: &dialect.split(sql),
                dialect,
                catalog: &catalog,
                search_path: &["public".into(), "shop".into()],
            };
            let kind = ObjectKind::Relation(Default::default());
            let object = ObjectRef::new(kind, ObjectName::new("shop", "orders"));
            let found = places(&script, &object, true);
            found.iter().map(|one| one.is_certain).collect()
        };
        assert_eq!(certain("select orders.id from shop.orders"), [true, true]);
        assert_eq!(certain("select orders.id from orders"), [false, false]);
        assert_eq!(
            certain("select orders.id from orders; select 1 from shop.orders"),
            [false, false, true]
        );
    }

    #[test]
    fn tells_apart_what_only_has_the_same_name() {
        let dialect = driver::by_id("postgres").unwrap().dialect();
        let sql = "select total, o.total, x.total from orders o, (select 1 as total) x; \
                   execute 'select total'";
        let mut catalog = Catalog::default();
        let relation = crate::catalog::Relation {
            name: "orders".into(),
            columns: vec![crate::catalog::Column {
                name: "total".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        catalog
            .schemas
            .push(std::sync::Arc::new(crate::catalog::Schema {
                name: "public".into(),
                loaded: true,
                relations: vec![relation],
                ..Default::default()
            }));
        let script = Script {
            sql,
            statements: &dialect.split(sql),
            dialect,
            catalog: &catalog,
            search_path: &["public".into()],
        };
        let object = ObjectRef::new(ObjectKind::Column, ObjectName::new("public", "orders"));
        let found = places(&script, &object.with_detail("total"), true);
        let certain: Vec<_> = found
            .iter()
            .map(|one| (one.range.start, one.is_certain))
            .collect();
        let string = sql.rfind("total").unwrap();
        assert_eq!(certain, [(7, true), (16, true), (string, false)]);
    }
}
