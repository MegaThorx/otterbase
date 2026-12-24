//! Writes `create table`. What a table has already keeps its own words, with
//! comments and whatever else isn't known here, and only what is different is
//! written anew.

use std::ops::Range;

use super::{Dialect as _, SqliteDialect};
use crate::{
    catalog::*,
    sqlite::{
        definition::{ColumnText, Rule, same_sql},
        introspect::{STRICT, Structure, WITHOUT_ROWID, actions, quoted_list, structure},
        value::Affinity,
    },
};

fn identifier(name: &str) -> String {
    SqliteDialect.identifier(name)
}

pub fn is_computed(column: &Column) -> bool {
    matches!(
        column.generated,
        Generated::Stored(_) | Generated::Virtual(_)
    )
}

pub fn has_option(table: &Relation, option: &str) -> bool {
    table
        .options
        .iter()
        .any(|other| other.eq_ignore_ascii_case(option))
}

/// The column that is another name for the rowid.
pub fn alias(table: &Relation) -> Option<&Column> {
    let key = table.primary_key()?;
    let [name] = key.columns.as_slice() else {
        return None;
    };
    let column = table.column(name)?;
    let is_integer = column.type_name.trim().eq_ignore_ascii_case("integer");
    let counts = column.generated == Generated::IdentityByDefault;
    // `primary key desc` behind a column is an old mistake that stays.
    let structure = table
        .source
        .as_deref()
        .and_then(|sql| structure(&table.name, sql));
    let parts = structure
        .into_iter()
        .flat_map(|structure| structure.text.columns);
    let mut parts = parts
        .filter(|text| text.name == *name)
        .flat_map(|text| text.parts);
    let is_mistake = parts.any(|part| {
        matches!(
            part.rule,
            Rule::PrimaryKey {
                descending: true,
                autoincrement: false,
                ..
            }
        )
    });
    ((is_integer || counts) && !has_option(table, WITHOUT_ROWID) && !is_mistake).then_some(column)
}

/// Whether the database itself keeps a column from being NULL, without having
/// been told to.
fn is_never_null(table: &Relation, column: &Column) -> bool {
    let is_key = table
        .primary_key()
        .is_some_and(|key| key.columns.contains(&column.name));
    is_key
        && (has_option(table, WITHOUT_ROWID) || has_option(table, STRICT) || alias(table).is_some())
}

pub fn is_not_null(table: &Relation, column: &Column) -> bool {
    !column.nullable && !is_never_null(table, column)
}

/// What SQLite refuses.
pub fn problems(table: &Relation, name_of: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut problems = Vec::new();
    if table.access_method.is_some() || table.kind != RelationKind::Table {
        return problems;
    }
    if has_option(table, WITHOUT_ROWID) {
        if table.primary_key().is_none() {
            problems.push("A table without rowid needs a primary key.".into());
        }
        if counts(table) {
            problems.push("A table without rowid can't count up a key.".into());
        }
    }
    if has_option(table, STRICT) {
        let known = ["int", "integer", "real", "text", "blob", "any"];
        for column in &table.columns {
            let name = type_name(column);
            if !known.iter().any(|known| name.eq_ignore_ascii_case(known)) {
                problems.push(format!(
                    "The type of {} has to be integer, real, text, blob, or any, because the \
                     table is strict.",
                    name_of(&column.name)
                ));
            }
        }
    }
    if !table.columns.is_empty() && table.columns.iter().all(is_computed) {
        problems.push("A table needs a column that isn't computed.".into());
    }
    let key = table
        .primary_key()
        .map(|key| key.columns.clone())
        .unwrap_or_default();
    for column in table.columns.iter().filter(|column| is_computed(column)) {
        if key.contains(&column.name) {
            problems.push(format!(
                "{} is computed, so it can't be in the key.",
                name_of(&column.name)
            ));
        }
    }
    problems
}

/// Whether a default is one of the few that can stand without parentheses.
pub fn is_constant(default: &str) -> bool {
    let text = default.trim();
    let bare = text.strip_prefix(['-', '+']).unwrap_or(text).trim_start();
    let is_string = |text: &str| {
        let inner = text
            .strip_prefix('\'')
            .and_then(|text| text.strip_suffix('\''));
        inner.is_some_and(|inner| !inner.replace("''", "").contains('\''))
    };
    let blob = text.strip_prefix(['x', 'X']);
    let number = !bare.is_empty()
        && bare.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && bare.parse::<f64>().is_ok();
    number
        || is_string(text)
        || blob.is_some_and(is_string)
        || ["null", "true", "false"]
            .iter()
            .any(|word| text.eq_ignore_ascii_case(word))
}

fn default(text: &str) -> String {
    let text = text.trim();
    let words = ["current_timestamp", "current_date", "current_time"];
    let is_plain = is_constant(text) || words.iter().any(|word| text.eq_ignore_ascii_case(word));
    match is_plain {
        true => text.to_owned(),
        false => format!("({text})"),
    }
}

fn type_name(column: &Column) -> String {
    let name = column.type_name.trim();
    // Only this word gives a column numbers.
    let counts = column.generated == Generated::IdentityByDefault;
    match counts && (name.is_empty() || Affinity::of(name) == Affinity::Integer) {
        true if !name.eq_ignore_ascii_case("integer") => "INTEGER".into(),
        _ => name.to_owned(),
    }
}

fn computed(column: &Column) -> Option<String> {
    match &column.generated {
        Generated::Stored(sql) => Some(format!("GENERATED ALWAYS AS ({sql}) STORED")),
        Generated::Virtual(sql) => Some(format!("GENERATED ALWAYS AS ({sql}) VIRTUAL")),
        _ => None,
    }
}

/// A column without its keys.
pub fn column(table: Option<&Relation>, column: &Column) -> String {
    let mut sql = identifier(&column.name);
    let mut add = |text: &str| {
        if !text.is_empty() {
            sql.push(' ');
            sql.push_str(text);
        }
    };
    add(&type_name(column));
    if let Some(collation) = &column.collation {
        add(&format!("COLLATE {}", identifier(collation)));
    }
    if table.map_or(!column.nullable, |table| is_not_null(table, column)) {
        if let Some(name) = column.not_null.as_ref().map(|not_null| &not_null.name)
            && !name.is_empty()
        {
            add(&format!("CONSTRAINT {}", identifier(name)));
        }
        add("NOT NULL");
    }
    if let Some(text) = &column.default {
        add(&format!("DEFAULT {}", default(text)));
    }
    add(&computed(column).unwrap_or_default());
    sql
}

pub fn foreign_key(key: &ForeignKey) -> String {
    let mut sql = format!(
        "FOREIGN KEY ({}) REFERENCES {}",
        quoted_list(&key.columns),
        identifier(&key.references.name)
    );
    if !key.referenced_columns.is_empty() {
        sql.push_str(&format!(" ({})", quoted_list(&key.referenced_columns)));
    }
    sql.push_str(&actions(key.on_update, key.on_delete));
    if key.deferrable {
        sql.push_str(" DEFERRABLE");
        if key.initially_deferred {
            sql.push_str(" INITIALLY DEFERRED");
        }
    }
    sql
}

/// `CONSTRAINT name `, if it has one.
fn named(name: &str, unnamed: bool) -> String {
    match unnamed || name.trim().is_empty() {
        true => String::new(),
        false => format!("CONSTRAINT {} ", identifier(name)),
    }
}

fn is_same_name(a: (&str, bool), b: (&str, bool)) -> bool {
    let name = |(name, unnamed): (&str, bool)| match unnamed || name.trim().is_empty() {
        true => None,
        false => Some(name.to_ascii_lowercase()),
    };
    name(a) == name(b)
}

/// Whether a primary key gives out numbers of its own.
fn counts(table: &Relation) -> bool {
    let columns = table.primary_key().map(|key| key.columns.as_slice());
    matches!(columns, Some([name]) if table.column(name).is_some_and(|column| {
        column.generated == Generated::IdentityByDefault
    }))
}

fn is_same_constraint(old: (&Relation, &Constraint), new: (&Relation, &Constraint)) -> bool {
    let ((old_table, old), (new_table, new)) = (old, new);
    old.kind == new.kind
        && is_same_name((&old.name, old.unnamed), (&new.name, new.unnamed))
        && same_sql(&old.definition, &new.definition)
        && (old.kind != ConstraintKind::PrimaryKey || counts(old_table) == counts(new_table))
}

pub fn is_same_foreign_key(old: &ForeignKey, new: &ForeignKey) -> bool {
    let same = |a: &[String], b: &[String]| {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
    };
    // Without columns, the primary key is meant.
    let same_target = old.referenced_columns.is_empty()
        || new.referenced_columns.is_empty()
        || same(&old.referenced_columns, &new.referenced_columns);
    is_same_name((&old.name, old.unnamed), (&new.name, new.unnamed))
        && same(&old.columns, &new.columns)
        && old
            .references
            .name
            .eq_ignore_ascii_case(&new.references.name)
        && same_target
        && (old.on_update, old.on_delete) == (new.on_update, new.on_delete)
        && old.deferrable == new.deferrable
        && old.initially_deferred == new.initially_deferred
}

/// The constraints of a table as text that isn't there yet: those that can
/// stand behind their column, and the others.
#[derive(Default)]
struct Written {
    behind: Vec<(String, String)>,
    alone: Vec<String>,
}

impl Written {
    fn constraint(&mut self, table: &Relation, constraint: &Constraint) {
        let name = named(&constraint.name, constraint.unnamed);
        let is_key = constraint.kind == ConstraintKind::PrimaryKey;
        if let (true, [column]) = (is_key, constraint.columns.as_slice()) {
            let plain = format!("PRIMARY KEY ({})", identifier(column));
            if counts(table) {
                let sql = format!("{name}PRIMARY KEY AUTOINCREMENT");
                return self.behind.push((column.clone(), sql));
            }
            if name.is_empty() && same_sql(&constraint.definition, &plain) {
                return self.behind.push((column.clone(), "PRIMARY KEY".into()));
            }
        }
        self.alone
            .push(format!("{name}{}", constraint.definition.trim()));
    }

    fn foreign_key(&mut self, key: &ForeignKey) {
        let name = named(&key.name, key.unnamed);
        self.alone.push(format!("{name}{}", foreign_key(key)));
    }

    fn behind(&self, column: &str) -> String {
        let own = self.behind.iter().filter(|(name, _)| name == column);
        own.map(|(_, sql)| format!(" {sql}")).collect()
    }
}

fn options(table: &Relation) -> String {
    let all = [(WITHOUT_ROWID, "WITHOUT ROWID"), (STRICT, "STRICT")];
    let own = all.iter().filter(|(option, _)| has_option(table, option));
    let own: Vec<_> = own.map(|(_, word)| *word).collect();
    match own.is_empty() {
        true => String::new(),
        false => format!(" {}", own.join(", ")),
    }
}

fn new_table(name: &str, table: &Relation) -> String {
    let mut written = Written::default();
    for constraint in &table.constraints {
        written.constraint(table, constraint);
    }
    for key in table.foreign_keys.iter().filter(|key| !key.is_virtual) {
        written.foreign_key(key);
    }
    let columns = table
        .columns
        .iter()
        .map(|own| column(Some(table), own) + &written.behind(&own.name));
    let lines: Vec<_> = columns.chain(written.alone.iter().cloned()).collect();
    format!(
        "CREATE TABLE {name} (\n    {}\n){}",
        lines.join(",\n    "),
        options(table)
    )
}

/// The statement that creates a table under this name.
pub fn create(name: &str, table: &Relation) -> String {
    let base = table
        .source
        .as_deref()
        .and_then(|sql| structure(&table.name, sql));
    match base {
        Some(base) => rewrite(name, &base, table),
        None => new_table(name, table),
    }
}

/// Text with replacements, given in any order.
struct Edits<'a> {
    sql: &'a str,
    /// The range in the whole text that `sql` is.
    range: Range<usize>,
    edits: Vec<(Range<usize>, String)>,
}

impl<'a> Edits<'a> {
    fn new(sql: &'a str, range: Range<usize>) -> Self {
        Self {
            sql,
            range,
            edits: Vec::new(),
        }
    }

    fn put(&mut self, range: Range<usize>, text: impl Into<String>) {
        self.edits.push((range, text.into()));
    }

    /// Takes something out with the space before it.
    fn cut(&mut self, range: Range<usize>) {
        let before = &self.sql[self.range.start..range.start];
        let spaces = before.len() - before.trim_end().len();
        self.put(range.start - spaces..range.end, "");
    }

    fn finish(mut self) -> String {
        self.edits
            .sort_by_key(|(range, _)| (range.start, range.end));
        let (mut text, mut at) = (String::new(), self.range.start);
        for (range, new) in &self.edits {
            text.push_str(&self.sql[at..range.start.max(at)]);
            text.push_str(new);
            at = range.end.max(at);
        }
        text.push_str(&self.sql[at..self.range.end]);
        text
    }
}

/// A piece of the list between the parentheses with what stands around it.
struct Item {
    lead: String,
    body: String,
    /// Up to the comma behind it.
    trail: String,
    /// Behind the comma, but on the same line.
    after: String,
}

/// Changes the text of a table so that it creates `table`.
fn rewrite(name: &str, base: &Structure, table: &Relation) -> String {
    let sql = base.relation.source.as_deref().unwrap_or_default();
    let old = &base.relation;
    let mut written = Written::default();
    // The constraints that stay, by their place in the text.
    let mut kept: Vec<(Option<usize>, usize)> = Vec::new();
    for constraint in &table.constraints {
        let same = old.constraints.iter().enumerate().find(|(ix, other)| {
            !kept.contains(&base.constraints[*ix])
                && is_same_constraint((old, other), (table, constraint))
        });
        match same {
            Some((ix, _)) => kept.push(base.constraints[ix]),
            None => written.constraint(table, constraint),
        }
    }
    for key in table.foreign_keys.iter().filter(|key| !key.is_virtual) {
        let same = old.foreign_keys.iter().enumerate().find(|(ix, other)| {
            !kept.contains(&base.foreign_keys[*ix]) && is_same_foreign_key(other, key)
        });
        match same {
            Some((ix, _)) => kept.push(base.foreign_keys[ix]),
            None => written.foreign_key(key),
        }
    }

    let (items, closing) = split(sql, base);
    let (columns, constraints) = items.split_at(base.text.columns.len());
    // New lines look like the others.
    let lead = items.iter().map(|item| item.lead.as_str());
    let mut lead = lead.filter(|lead| lead.contains('\n')).map(|lead| {
        let last = lead.rfind('\n').unwrap_or(0);
        let line = &lead[last..];
        &line[..line.len() - line.trim_start().len()]
    });
    let lead = lead.next_back().unwrap_or(" ");
    let new = |body: String| Item {
        lead: lead.to_owned(),
        body,
        trail: String::new(),
        after: String::new(),
    };
    let mut list: Vec<Item> = Vec::new();
    for own in &table.columns {
        let known = old.columns.iter().position(|other| other.name == own.name);
        let Some(ix) = known else {
            list.push(new(column(Some(table), own) + &written.behind(&own.name)));
            continue;
        };
        let text = &base.text.columns[ix];
        let is_kept = |part: usize| kept.contains(&(Some(ix), part));
        let mut body = edited(sql, text, (old, &old.columns[ix]), (table, own), is_kept);
        body.push_str(&written.behind(&own.name));
        list.push(Item {
            lead: columns[ix].lead.clone(),
            body,
            trail: columns[ix].trail.clone(),
            after: columns[ix].after.clone(),
        });
    }
    for (ix, item) in constraints.iter().enumerate() {
        if kept.contains(&(None, ix)) || is_unknown(base, ix) {
            list.push(Item {
                lead: item.lead.clone(),
                body: item.body.clone(),
                trail: item.trail.clone(),
                after: item.after.clone(),
            });
        }
    }
    list.extend(written.alone.into_iter().map(new));

    let mut text = String::new();
    text.push_str(&sql[..base.text.name.start]);
    text.push_str(name);
    text.push_str(&sql[base.text.name.end..base.text.inner.start]);
    for (ix, item) in list.iter().enumerate() {
        let starts_line = item.lead.is_empty() && !text.ends_with(['(', '\n', ' ']);
        text.push_str(if starts_line { " " } else { "" });
        text.push_str(&item.lead);
        text.push_str(&item.body);
        text.push_str(&item.trail);
        if ix + 1 < list.len() {
            text.push(',');
        }
        text.push_str(&item.after);
        let has_comment = item.after.contains("--") || item.trail.contains("--");
        if has_comment && !text.ends_with('\n') {
            let next = list.get(ix + 1).map(|next| next.lead.as_str());
            let is_ended = match next {
                Some(lead) => lead.starts_with(['\n', '\r']),
                None => closing.starts_with(['\n', '\r']),
            };
            text.push_str(if is_ended { "" } else { "\n" });
        }
    }
    text.push_str(closing);
    let rest = &sql[base.text.inner.end..];
    if options(old) == options(table) {
        text.push_str(rest);
    } else {
        text.push(')');
        text.push_str(&options(table));
    }
    text
}

/// A constraint that has a place in the text but none in the catalog, such as
/// a name without anything behind it.
fn is_unknown(base: &Structure, ix: usize) -> bool {
    let place = (None, ix);
    !base.constraints.contains(&place) && !base.foreign_keys.contains(&place)
}

/// Also returns the space before the last parenthesis.
fn split<'a>(sql: &'a str, base: &Structure) -> (Vec<Item>, &'a str) {
    let columns = base.text.columns.iter().map(|column| column.range.clone());
    let constraints = base.text.constraints.iter().map(|part| part.range.clone());
    let ranges: Vec<Range<usize>> = columns.chain(constraints).collect();
    let mut items = Vec::with_capacity(ranges.len());
    let mut closing = "";
    let mut at = base.text.inner.start;
    for (ix, range) in ranges.iter().enumerate() {
        let next = ranges
            .get(ix + 1)
            .map_or(base.text.inner.end, |next| next.start);
        let behind = &sql[range.end..next];
        let comma = comma(behind);
        let (trail, rest) = match comma {
            Some(at) => (&behind[..at], &behind[at + 1..]),
            // Constraints don't need one.
            None if ix + 1 < ranges.len() => ("", behind),
            None => {
                let trail = behind.trim_end();
                closing = &behind[trail.len()..];
                (trail, "")
            }
        };
        let line = rest
            .find('\n')
            .filter(|end| !rest[..*end].trim().is_empty());
        let after = line.map_or("", |end| &rest[..end]);
        items.push(Item {
            lead: sql[at..range.start].to_owned(),
            body: sql[range.clone()].to_owned(),
            trail: trail.to_owned(),
            after: after.to_owned(),
        });
        at = next - rest.len() + after.len();
    }
    (items, closing)
}

/// The comma in the space between two items, which can hold comments.
fn comma(text: &str) -> Option<usize> {
    use crate::{dialect::tokens, sqlite::dialect::RULES};
    let mut all = tokens(text, &RULES);
    all.find(|token| &text[token.range.clone()] == ",")
        .map(|token| token.range.start)
}

/// The text of a column, changed to what it is now.
fn edited(
    sql: &str,
    text: &ColumnText,
    (_, old): (&Relation, &Column),
    (table, new): (&Relation, &Column),
    is_kept: impl Fn(usize) -> bool,
) -> String {
    let mut edits = Edits::new(sql, text.range.clone());
    let mut end = String::new();
    let (was, is) = (old.type_name.trim(), type_name(new));
    if !was.eq_ignore_ascii_case(&is) {
        match (was.is_empty(), is.is_empty()) {
            (true, _) => edits.put(text.name_range.end..text.name_range.end, format!(" {is}")),
            (false, true) => edits.cut(text.type_range.clone()),
            (false, false) => edits.put(text.type_range.clone(), is),
        }
    }
    let has = |rule: fn(&Rule) -> bool| text.parts.iter().filter(move |part| rule(&part.rule));
    let is_not_null = is_not_null(table, new);
    if new.nullable || is_not_null {
        let mut parts = has(|rule| matches!(rule, Rule::NotNull)).peekable();
        if is_not_null && parts.peek().is_none() {
            end.push_str(" NOT NULL");
        }
        if !is_not_null {
            parts.for_each(|part| edits.cut(part.range.clone()));
        }
    }
    let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
        (Some(a), Some(b)) => same_sql(a, b),
        (a, b) => a == b,
    };
    let mut replace = |rule: fn(&Rule) -> bool, text: Option<String>| {
        // Of several, the last one counts.
        let parts: Vec<_> = has(rule).collect();
        for (ix, part) in parts.iter().enumerate() {
            match &text {
                Some(text) if ix + 1 == parts.len() => {
                    edits.put(part.body.clone(), text.clone());
                }
                _ => edits.cut(part.range.clone()),
            }
        }
        if let (true, Some(text)) = (parts.is_empty(), text) {
            end.push(' ');
            end.push_str(&text);
        }
    };
    if !same(&old.default, &new.default) {
        let text = new.default.as_ref();
        let text = text.map(|text| format!("DEFAULT {}", default(text)));
        replace(|rule| matches!(rule, Rule::Default(_)), text);
    }
    if !same(&old.collation, &new.collation) {
        let text = new.collation.as_ref();
        let text = text.map(|name| format!("COLLATE {}", identifier(name)));
        replace(|rule| matches!(rule, Rule::Collate(_)), text);
    }
    let is_same_value = match (&old.generated, &new.generated) {
        (Generated::Stored(a), Generated::Stored(b))
        | (Generated::Virtual(a), Generated::Virtual(b)) => same_sql(a, b),
        _ => !is_computed(old) && !is_computed(new),
    };
    if !is_same_value {
        replace(|rule| matches!(rule, Rule::Generated { .. }), computed(new));
    }
    for (ix, part) in text.parts.iter().enumerate() {
        let is_constraint = matches!(
            part.rule,
            Rule::PrimaryKey { .. } | Rule::Unique { .. } | Rule::Check(_) | Rule::ForeignKey(_)
        );
        if is_constraint && !is_kept(ix) {
            edits.cut(part.range.clone());
        }
    }
    edits.finish() + &end
}
