//! What changing a column takes, and what that does to its rows.

use std::collections::HashSet;

use super::super::{
    Stage, id, literal, names, parameters, parts::canonical_type, qualified, relation, wrapped,
};
use super::fates::{ColumnFate, is_integer, is_text};
use super::{Alter, tables::Table};
use crate::{
    Dialect as _,
    catalog::*,
    ddl::Warning,
    dialect::{TokenKind, tokens},
    postgres::PostgresDialect,
};

impl<'a, 'f> Alter<'a, 'f> {
    pub(super) fn drop_columns(&mut self, table: &Table<'a, 'f>) {
        for column in &table.old.columns {
            let is_gone = self.fates.column(&table.name, &column.name) == Some(ColumnFate::Gone);
            let early = self.fates.is_dropped_early(&table.name, &column.name);
            if is_gone && !early && table.declares(column) {
                let warnings = losing(column);
                let name = id(&column.name);
                self.clause_with(format!("DROP COLUMN {name}"), warnings);
            }
        }
    }

    pub(super) fn retype_columns(&mut self, table: &Table<'a, 'f>) {
        for (old, new) in table.columns() {
            if self.fates.column(&table.name, &new.name) != Some(ColumnFate::Retyped)
                || !table.declares(old)
            {
                continue;
            }
            let name = id(&new.name);
            let at = (table.name.clone(), new.name.clone());
            let is_plain = old.generated == Generated::No;
            if is_plain && old.default.is_some() && !self.fates.defaults.contains(&at) {
                self.clause(format!("ALTER COLUMN {name} DROP DEFAULT"));
            }
            let (from, to) = (
                canonical_type(&old.type_name),
                canonical_type(&new.type_name),
            );
            // The type is made anew, and the old one is aside until later.
            let conversion = match from == to && old.collation == new.collation {
                true => Conversion {
                    using: Some(format!("{name}::text::{}", new.type_name)),
                    warnings: vec![
                        Warning::Rewrites,
                        Warning::MayFail(format!(
                            "Fails if {} has values that the new type doesn't.",
                            new.name
                        )),
                    ],
                },
                false => convert(&new.name, &from, &to, &new.type_name),
            };
            let collation = new.collation.as_ref();
            let collation = collation.map_or(String::new(), |c| format!(" COLLATE {c}"));
            let using = conversion.using;
            let using = using.map_or(String::new(), |using| format!(" USING {using}"));
            self.clause_with(
                format!(
                    "ALTER COLUMN {name} TYPE {}{collation}{using}",
                    new.type_name
                ),
                conversion.warnings,
            );
            if let (Generated::No, Some(default)) = (&new.generated, &new.default)
                && !table.deferred
            {
                self.clause(format!("ALTER COLUMN {name} SET DEFAULT {default}"));
            }
        }
    }

    pub(super) fn add_columns(&mut self, table: &Table<'a, 'f>) {
        for column in &table.new.columns {
            if !self.is_fresh(table, column) || !table.declares(column) {
                continue;
            }
            let mut column = column.clone();
            let mut warnings = Vec::new();
            let is_serial = self.writer.serial(table.schema, table.new, &column);
            let sequence = table.identity(self.to, &column.name);
            let computed = matches!(column.generated, Generated::Stored(_));
            let is_volatile = column.default.as_deref().is_some_and(is_volatile);
            if is_serial.is_some() || sequence.is_some() || computed || is_volatile {
                warnings.push(Warning::Rewrites);
                if computed && !column.nullable {
                    warnings.push(Warning::MayFail(format!(
                        "Fails if {} comes out empty for any row.",
                        column.name
                    )));
                }
            } else if !column.nullable
                && column.default.is_none()
                && column.generated == Generated::No
            {
                warnings.push(Warning::MayFail(format!(
                    "Fails if the table has rows, since {} would be empty in them.",
                    column.name
                )));
            }
            if let Some(serial) = is_serial {
                column.type_name = serial.to_owned();
                column.default = None;
            } else if table.deferred && column.generated == Generated::No {
                column.default = None;
            }
            let sequence = sequence.map(|sequence| (&table.name, sequence));
            let line = relation::own_column(&column, sequence, &table.new.name);
            self.clause_with(format!("ADD COLUMN {line}"), warnings);
        }
    }

    /// New, or dropped and added again.
    pub(super) fn is_fresh(&self, table: &Table, column: &Column) -> bool {
        table.old.column(&column.name).is_none()
            || self.fates.column(&table.name, &column.name) == Some(ColumnFate::Again)
    }

    /// Everything but the type of the columns that stay.
    pub(super) fn change_columns(&mut self, table: &Table<'a, 'f>) {
        let new_key: HashSet<&String> = table
            .parts
            .constraints
            .new
            .iter()
            .filter(|constraint| constraint.kind == ConstraintKind::PrimaryKey)
            .flat_map(|constraint| &constraint.columns)
            .collect();
        for (old, new) in table.columns() {
            if self.is_fresh(table, new) {
                continue;
            }
            let name = id(&new.name);
            let is_early = self
                .fates
                .defaults
                .contains(&(table.name.clone(), new.name.clone()));
            if table.declares(old) && is_identity(old) && !is_identity(new) && !is_early {
                self.clause(format!("ALTER COLUMN {name} DROP IDENTITY"));
            }
            let stored = |column: &Column| match &column.generated {
                Generated::Stored(sql) | Generated::Virtual(sql) => Some(sql.clone()),
                _ => None,
            };
            let at = (table.name.clone(), new.name.clone());
            match (stored(old), stored(new)) {
                (Some(_), None) if !self.fates.defaults.contains(&at) => {
                    self.clause(format!("ALTER COLUMN {name} DROP EXPRESSION"));
                }
                (Some(a), Some(b)) if a != b && table.declares(old) => {
                    let warnings = match new.generated {
                        Generated::Stored(_) => vec![Warning::Rewrites],
                        _ => Vec::new(),
                    };
                    let expression = wrapped(&b);
                    self.clause_with(
                        format!("ALTER COLUMN {name} SET EXPRESSION AS {expression}"),
                        warnings,
                    );
                }
                _ => {}
            }
            self.change_default(table, old, new);
            self.change_not_null(table, old, new, new_key.contains(&new.name));
            if table.declares(old) && is_identity(new) {
                self.change_identity(table, old, new);
            }
        }
    }

    fn change_default(&mut self, table: &Table<'a, 'f>, old: &Column, new: &Column) {
        let name = id(&new.name);
        let is_retyped = self.fates.column(&table.name, &new.name) == Some(ColumnFate::Retyped);
        let plain = |column: &Column| match column.generated {
            Generated::No => column.default.clone(),
            _ => None,
        };
        let at = (table.name.clone(), new.name.clone());
        let before = match (is_retyped, table.declares(old)) {
            // It was dropped, and is already set again.
            (true, true) if !table.deferred => return,
            (true, true) => None,
            // The parent has passed on its own.
            (true, false) => table.parent_column(self.to, &new.name).and_then(plain),
            _ if self.fates.defaults.contains(&at) => None,
            _ => plain(old),
        };
        let after = plain(new);
        if before == after {
            return;
        }
        let change = match after {
            Some(default) => format!("ALTER COLUMN {name} SET DEFAULT {default}"),
            None => format!("ALTER COLUMN {name} DROP DEFAULT"),
        };
        match table.deferred || table.has_children {
            // Otherwise the children would get it as well.
            true => {
                let stage = if table.deferred {
                    Stage::Complete
                } else {
                    Stage::Create
                };
                let target = qualified(&table.name);
                let word = super::super::relation_word(table.new.kind);
                self.writer
                    .write(stage, format!("ALTER {word} ONLY {target} {change}"));
            }
            false => self.clause(change),
        }
    }

    fn change_not_null(&mut self, table: &Table<'a, 'f>, old: &Column, new: &Column, key: bool) {
        let name = id(&new.name);
        let mut nullable = old.nullable;
        if !table.declares(old) {
            let parent_was = table.parent_column(self.from, &new.name);
            let parent_is = table.parent_column(self.to, &new.name);
            if let (Some(was), Some(is)) = (parent_was, parent_is)
                && was.nullable != is.nullable
            {
                nullable = is.nullable;
            }
        }
        let open = |column: &Column| {
            let rule = column.not_null.as_ref();
            rule.is_some_and(|rule| rule.not_validated)
        };
        let warnings = || {
            vec![
                Warning::Scans,
                Warning::MayFail(format!("Fails if {} is empty in any row.", new.name)),
            ]
        };
        match (nullable, new.nullable) {
            (true, false) => {
                let rule = relation::not_null(new, &table.new.name);
                if let Some(rule) = new.not_null.as_ref().filter(|_| open(new)) {
                    let rule = id(&rule.name);
                    self.clause(format!("ADD CONSTRAINT {rule} NOT NULL {name} NOT VALID"));
                } else if let Some(rest) = rule.strip_prefix(" CONSTRAINT ") {
                    let rest = rest.replacen(" NOT NULL", &format!(" NOT NULL {name}"), 1);
                    self.clause_with(format!("ADD CONSTRAINT {rest}"), warnings());
                } else if !key || is_identity(new) {
                    self.clause_with(format!("ALTER COLUMN {name} SET NOT NULL"), warnings());
                }
            }
            (false, true) => self.clause(format!("ALTER COLUMN {name} DROP NOT NULL")),
            (false, false) => {
                let (Some(was), Some(is)) = (&old.not_null, &new.not_null) else {
                    return;
                };
                if (is.inherited || was.inherited) && !table.moved {
                    return;
                }
                if was.name != is.name && !is.name.is_empty() {
                    let (was, is) = (id(&was.name), id(&is.name));
                    let target = &table.target;
                    self.writer.write(
                        Stage::Create,
                        format!("ALTER {target} RENAME CONSTRAINT {was} TO {is}"),
                    );
                }
                if was.no_inherit != is.no_inherit {
                    let word = if is.no_inherit {
                        "NO INHERIT"
                    } else {
                        "INHERIT"
                    };
                    self.clause(format!("ALTER CONSTRAINT {} {word}", id(&is.name)));
                }
                if open(old) && !open(new) {
                    self.clause_with(format!("VALIDATE CONSTRAINT {}", id(&is.name)), warnings());
                }
            }
            (true, true) => {}
        }
    }

    fn change_identity(&mut self, table: &Table<'a, 'f>, old: &Column, new: &Column) {
        let name = id(&new.name);
        let word = match new.generated {
            Generated::IdentityAlways => "ALWAYS",
            _ => "BY DEFAULT",
        };
        let sequence = table.identity(self.to, &new.name);
        if !is_identity(old) {
            let identity = relation::identity(word, &new.name, sequence.map(|s| (&table.name, s)));
            self.clause(format!("ALTER COLUMN {name} ADD {identity}"));
            let sequence = match sequence {
                Some(sequence) => ObjectName::new(&table.name.schema, &sequence.name),
                None => ObjectName::new(
                    &table.name.schema,
                    names::automatic(&table.name.name, &new.name, "seq"),
                ),
            };
            self.continue_counting(table, &new.name, &sequence);
            return;
        }
        if old.generated != new.generated {
            self.clause(format!("ALTER COLUMN {name} SET GENERATED {word}"));
        }
        let before = table.identity(self.from, &old.name);
        if let (Some(before), Some(after)) = (before, sequence) {
            // It takes on the new type together with the column.
            let mut before = before.clone();
            if before.type_name != after.type_name {
                if before.max == highest(&before.type_name) {
                    before.max = highest(&after.type_name);
                }
                if before.min == lowest(&before.type_name) {
                    before.min = lowest(&after.type_name);
                }
                before.type_name.clone_from(&after.type_name);
            }
            let object = self.writer.object.clone();
            self.change_counting(table.schema, &before, after);
            self.writer.object = object;
        }
    }

    /// Numbers that rows have already must not come again.
    pub(super) fn continue_counting(
        &mut self,
        table: &Table<'a, 'f>,
        column: &str,
        sequence: &ObjectName,
    ) {
        let sequence = literal(&qualified(sequence));
        let (column, name) = (id(column), qualified(&table.name));
        self.writer.write(
            Stage::Complete,
            format!(
                "SELECT setval({sequence}, max({column})) FROM {name} HAVING max({column}) > 0"
            ),
        );
    }

    /// How columns are kept. These never reach the children of a table.
    pub(super) fn change_settings(&mut self, table: &Table<'a, 'f>) {
        let major = self.options.major;
        for new in &table.new.columns {
            let empty = Column::default();
            let old = match self.is_fresh(table, new) {
                true => &empty,
                false => table.old.column(&new.name).unwrap_or(&empty),
            };
            let is_retyped = self.fates.column(&table.name, &new.name) == Some(ColumnFate::Retyped);
            let kept = |setting: &Option<String>| setting.clone().filter(|_| !is_retyped);
            let mut changes = Vec::new();
            let storage = kept(&old.storage);
            if storage != new.storage {
                let usual = match new.type_name.starts_with("numeric") {
                    _ if major >= 16 => "DEFAULT",
                    true => "MAIN",
                    false => "EXTENDED",
                };
                let storage = new.storage.as_deref().unwrap_or(usual);
                changes.push(format!("SET STORAGE {storage}"));
            }
            if kept(&old.compression) != new.compression {
                let compression = new.compression.as_deref().unwrap_or("default");
                changes.push(format!("SET COMPRESSION {compression}"));
            }
            if old.statistics != new.statistics {
                changes.push(format!("SET STATISTICS {}", new.statistics.unwrap_or(-1)));
            }
            changes.extend(change_parameters(&old.options, &new.options));
            // A new column says so itself.
            if old.foreign_options != new.foreign_options && !self.is_fresh(table, new) {
                changes.push(change_foreign_options(
                    &old.foreign_options,
                    &new.foreign_options,
                ));
            }
            let (word, name) = (super::super::relation_word(table.new.kind), id(&new.name));
            let only = if table.has_children { "ONLY " } else { "" };
            let target = qualified(&table.name);
            for change in changes {
                self.writer.write(
                    Stage::Create,
                    format!("ALTER {word} {only}{target} ALTER COLUMN {name} {change}"),
                );
            }
        }
    }
}

pub(super) fn losing(column: &Column) -> Vec<Warning> {
    match column.generated {
        Generated::Stored(_) | Generated::Virtual(_) => Vec::new(),
        _ => vec![Warning::LosesData(format!(
            "The values of {} are lost.",
            column.name
        ))],
    }
}

pub(super) fn is_identity(column: &Column) -> bool {
    matches!(
        column.generated,
        Generated::IdentityAlways | Generated::IdentityByDefault
    )
}

pub(super) fn highest(type_name: &str) -> i64 {
    match type_name {
        "smallint" => i64::from(i16::MAX),
        "integer" => i64::from(i32::MAX),
        _ => i64::MAX,
    }
}

pub(super) fn lowest(type_name: &str) -> i64 {
    match type_name {
        "smallint" => i64::from(i16::MIN),
        "integer" => i64::from(i32::MIN),
        _ => i64::MIN,
    }
}

/// `SET (…)` and `RESET (…)`.
pub(super) fn change_parameters(old: &[String], new: &[String]) -> Vec<String> {
    let name = |option: &String| option.split('=').next().unwrap_or_default().to_owned();
    let mut changes = Vec::new();
    let gone: Vec<String> = old
        .iter()
        .map(name)
        .filter(|old| !new.iter().any(|new| name(new) == *old))
        .collect();
    if !gone.is_empty() {
        changes.push(format!("RESET ({})", gone.join(", ")));
    }
    let set: Vec<String> = new
        .iter()
        .filter(|new| !old.contains(new))
        .cloned()
        .collect();
    if !set.is_empty() {
        changes.push(format!("SET ({})", parameters(&set)));
    }
    changes
}

/// `OPTIONS (ADD …, SET …, DROP …)`
pub(super) fn change_foreign_options(old: &[String], new: &[String]) -> String {
    let split = |option: &String| {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        (name.to_owned(), value.to_owned())
    };
    let (old, new): (Vec<_>, Vec<_>) = (
        old.iter().map(split).collect(),
        new.iter().map(split).collect(),
    );
    let mut changes = Vec::new();
    for (name, value) in &new {
        match old.iter().find(|(other, _)| other == name) {
            Some((_, before)) if before == value => {}
            Some(_) => changes.push(format!("SET {} {}", id(name), literal(value))),
            None => changes.push(format!("ADD {} {}", id(name), literal(value))),
        }
    }
    for (name, _) in &old {
        if !new.iter().any(|(other, _)| other == name) {
            changes.push(format!("DROP {}", id(name)));
        }
    }
    format!("OPTIONS ({})", changes.join(", "))
}

/// Whether every row could get another value, so that the server has to write
/// them all.
fn is_volatile(default: &str) -> bool {
    let tokens: Vec<_> = tokens(default, PostgresDialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    tokens.windows(2).any(|pair| {
        let word = default[pair[0].range.clone()].to_ascii_lowercase();
        pair[0].kind == TokenKind::Word
            && &default[pair[1].range.clone()] == "("
            && !matches!(
                word.as_str(),
                "now"
                    | "varchar"
                    | "varying"
                    | "char"
                    | "character"
                    | "numeric"
                    | "bit"
                    | "timestamp"
                    | "time"
                    | "interval"
                    | "current_timestamp"
                    | "current_time"
                    | "localtimestamp"
                    | "localtime"
                    | "transaction_timestamp"
                    | "statement_timestamp"
                    | "lower"
                    | "upper"
                    | "make_date"
                    | "make_interval"
                    | "date_trunc"
                    | "jsonb_build_object"
                    | "jsonb_build_array"
            )
    })
}

struct Conversion {
    using: Option<String>,
    warnings: Vec<Warning>,
}

/// Whether the server turns one type into the other without being told how.
pub(super) fn follows(from: &str, to: &str) -> bool {
    convert("", from, to, to).using.is_none()
}

/// Turns values of one type into another. Both names are canonical, and
/// `written` is how the new one was given.
fn convert(column: &str, from: &str, to: &str, written: &str) -> Conversion {
    let (from_base, from_size) = split(from);
    let (to_base, to_size) = split(to);
    let loses = |what: &str| Warning::LosesData(format!("{what} of {column} is lost."));
    let may_fail = |why: &str| Warning::MayFail(format!("Fails if {column} has {why}."));
    let mut warnings = vec![Warning::Rewrites];
    let mut using = None;
    let name = id(column);
    if is_text(from) && is_text(to) {
        // Longer is only another rule, not another value.
        let limit = |base: &str, size: &[i64]| match base {
            "text" => i64::MAX,
            _ => size.first().copied().unwrap_or(i64::MAX),
        };
        let shorter = limit(&to_base, &to_size) < limit(&from_base, &from_size);
        if shorter {
            warnings.push(may_fail("longer values"));
        } else if from_base != "character" && to_base != "character" {
            warnings.clear();
        }
        return Conversion { using, warnings };
    }
    let number = |base: &str| match base {
        "smallint" => 2,
        "integer" => 4,
        "bigint" => 8,
        "real" => 20,
        "double precision" => 30,
        "numeric" => 40,
        "money" => 50,
        _ => 0,
    };
    let time = |base: &str| {
        matches!(
            base,
            "date" | "timestamp without time zone" | "timestamp with time zone"
        )
    };
    match (number(&from_base), number(&to_base)) {
        (a, b) if a > 0 && b > 0 => {
            if from_base == "numeric" && to_base == "numeric" {
                let shape = |size: &[i64]| {
                    let precision = size.first().copied();
                    precision.map(|p| (p, size.get(1).copied().unwrap_or(0)))
                };
                match (shape(&from_size), shape(&to_size)) {
                    (_, None) => warnings.clear(),
                    (Some((p, s)), Some((q, t))) => {
                        if s == t && q >= p {
                            warnings.clear();
                        }
                        if t < s {
                            warnings.push(loses("The precision"));
                        }
                        if q - t < p - s {
                            warnings.push(may_fail("larger values"));
                        }
                    }
                    (None, Some(_)) => {
                        warnings.push(loses("The precision"));
                        warnings.push(may_fail("larger values"));
                    }
                }
            } else if is_integer(&to_base) {
                if a > 8 {
                    warnings.push(loses("What is behind the decimal point"));
                }
                if a > b {
                    warnings.push(may_fail("larger values"));
                }
            } else if a > b || b == 20 && a >= 4 || b == 30 && a == 8 {
                warnings.push(loses("The precision"));
                if a > b {
                    warnings.push(may_fail("larger values"));
                }
            } else if b == 40 && !to_size.is_empty() {
                if a >= 20 {
                    warnings.push(loses("The precision"));
                }
                warnings.push(may_fail("larger values"));
            } else if b == 50 {
                warnings.push(loses("The precision"));
                warnings.push(may_fail("larger values"));
                using = (a == 20 || a == 30).then(|| format!("{name}::numeric::money"));
            }
        }
        _ if time(&from_base) && time(&to_base) => {
            if to_base == "date" && from_base != "date" {
                warnings.push(loses("The time"));
            } else if from_base == to_base {
                let digits = |size: &[i64]| size.first().copied().unwrap_or(6);
                match digits(&to_size) < digits(&from_size) {
                    true => warnings.push(loses("The precision")),
                    false => warnings.clear(),
                }
            } else if from_base != "date" {
                warnings.push(Warning::Note(
                    "The time zone of the session decides what the times become.".into(),
                ));
            }
        }
        _ if is_text(to) => {
            if !to_size.is_empty() {
                warnings.push(may_fail("longer values"));
            }
        }
        _ if matches!(
            (from_base.as_str(), to_base.as_str()),
            ("json", "jsonb") | ("jsonb", "json") | ("inet", "cidr") | ("cidr", "inet")
        ) =>
        {
            if to_base == "cidr" {
                warnings.push(loses("The host"));
            }
        }
        _ => {
            // The length would cut off what is too long without a word.
            let bare = match written.split_once('(') {
                Some((start, rest)) if !written.starts_with('"') => {
                    let end = rest.split_once(')').map_or("", |(_, end)| end);
                    format!("{}{end}", start.trim_end())
                }
                _ => written.to_owned(),
            };
            let direct = is_text(from)
                || matches!(
                    (from_base.as_str(), to_base.as_str()),
                    ("integer", "boolean") | ("boolean", "integer")
                );
            using = Some(match direct {
                true => format!("{name}::{bare}"),
                false => format!("{name}::text::{bare}"),
            });
            warnings.push(Warning::MayFail(format!(
                "Fails if {column} has values that can't be read as {written}."
            )));
        }
    }
    Conversion { using, warnings }
}

/// `numeric(10,2)` as `numeric` and its numbers.
fn split(name: &str) -> (String, Vec<i64>) {
    let Some((start, rest)) = name.split_once('(') else {
        return (name.to_owned(), Vec::new());
    };
    let Some((sizes, end)) = rest.split_once(')') else {
        return (name.to_owned(), Vec::new());
    };
    let sizes = sizes.split(',').filter_map(|size| size.trim().parse().ok());
    (format!("{start}{end}"), sizes.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(from: &str, to: &str) -> (Option<String>, Vec<&'static str>) {
        let conversion = convert("a", &canonical_type(from), &canonical_type(to), to);
        let words = conversion.warnings.iter().map(|warning| match warning {
            Warning::LosesData(_) => "loses",
            Warning::MayFail(_) => "fails",
            Warning::Rewrites => "rewrites",
            _ => "other",
        });
        (conversion.using, words.collect())
    }

    #[test]
    fn conversions_warn_about_what_they_do() {
        for (from, to, warnings) in [
            ("varchar(10)", "varchar(20)", vec![]),
            ("varchar(10)", "text", vec![]),
            ("text", "varchar", vec![]),
            ("text", "varchar(5)", vec!["rewrites", "fails"]),
            ("integer", "bigint", vec!["rewrites"]),
            ("bigint", "integer", vec!["rewrites", "fails"]),
            ("numeric(5,2)", "numeric(7,2)", vec![]),
            ("numeric(5,2)", "numeric", vec![]),
            ("numeric(5,2)", "numeric(5,1)", vec!["rewrites", "loses"]),
            ("numeric", "integer", vec!["rewrites", "loses", "fails"]),
            ("timestamptz", "date", vec!["rewrites", "loses"]),
            ("timestamp(3)", "timestamp", vec![]),
            ("json", "jsonb", vec!["rewrites"]),
        ] {
            assert_eq!(shown(from, to), (None, warnings), "{from} to {to}");
        }
        assert_eq!(shown("text", "varchar(3)[]").0.unwrap(), "a::varchar[]");
        assert_eq!(shown("text", "numeric(5,2)").0.unwrap(), "a::numeric");
        assert_eq!(shown("date", "integer").0.unwrap(), "a::text::integer");
    }

    #[test]
    fn options_change_one_by_one() {
        let options = |list: &[&str]| list.iter().map(|o| (*o).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            change_parameters(&options(&["a=1", "b=2"]), &options(&["b=3", "c=4"])),
            ["RESET (a)", "SET (b = 3, c = 4)"]
        );
        assert_eq!(
            change_foreign_options(&options(&["a=1", "b=2"]), &options(&["b=3", "c=4"])),
            "OPTIONS (SET b '3', ADD c '4', DROP a)"
        );
    }

    #[test]
    fn some_defaults_differ_from_row_to_row() {
        assert!(is_volatile("gen_random_uuid()"));
        assert!(is_volatile("nextval('a'::regclass)"));
        assert!(!is_volatile("now()"));
        assert!(!is_volatile("'a(b)'::character varying(3)"));
        assert!(!is_volatile("CURRENT_TIMESTAMP"));
    }
}
